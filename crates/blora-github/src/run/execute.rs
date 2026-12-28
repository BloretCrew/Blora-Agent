// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::api::GithubApi;
use crate::error::Result;
use crate::event::{self, ParseHint, ParsedEvent};
use crate::git::Repo;
use crate::http::Http;
use crate::mention;
use crate::prompt::{self, Trigger};

use super::branch::prepare as prepare_branch;
use super::context::{from_payload, load as load_context};
use super::notifications::{ensure_permission, publish, watch_reaction};
use super::preserve::preserve_edits;
use super::prompt_build::{build as build_prompt, session_title};
use super::{AgentDriver, Config, Report, Status, failed, report, token_of};

pub fn execute<H: Http, R: Repo, A: AgentDriver>(
    config: &Config,
    http: &H,
    repo: &R,
    agent: &A,
) -> Result<Report> {
    let event = event::parse(
        &config.event,
        &ParseHint {
            event_name: config.event_name.clone(),
            repository: config.repository.clone(),
            actor: config.actor.clone(),
            delivery_id: config.delivery_id.clone(),
            run_id: Some(config.run_id.clone()),
        },
    )?;
    if is_ignored_bot(&event, &config.ignored_bots) {
        return Ok(report(
            Status::Skipped,
            "忽略 Blora 或配置忽略的机器人评论，避免循环触发。",
            "",
            None,
            None,
            false,
        ));
    }
    if event.is_comment() && mention::find_mention(&event.comment_body, &config.mentions).is_none()
    {
        return Ok(report(
            Status::Skipped,
            "评论里没有触发词，已跳过。",
            "",
            None,
            None,
            false,
        ));
    }
    let trigger =
        prompt::trigger_text(&event, &config.mentions, config.prompt_override.as_deref())?;
    if config.dry_run {
        return dry_run(config, http, &event, &trigger);
    }
    let token = token_of(config)?;
    let api = GithubApi::new(http, token, &config.api_base);
    if let Some(message) = ensure_permission(&api, &event)? {
        let _ = publish(&api, &event, token, &message, None, &config.git_host);
        return Ok(failed(&message));
    }
    if let Some(message) = duplicate_run(&api, &event, &config.run_id)? {
        return Ok(report(Status::Skipped, &message, "", None, None, false));
    }
    if !config.crewrouter_oidc_base.trim().is_empty()
        && let Err(err) =
            blora_crewrouter::connect_github_actions_oidc(&config.crewrouter_oidc_base)
    {
        let message = format!("CrewRouter OIDC 初始化失败：{err}");
        let _ = publish(&api, &event, token, &message, None, &config.git_host);
        return Ok(failed(&message));
    }
    let _eyes = watch_reaction(&api, &event);
    match work(config, http, repo, agent, &api, &event, &trigger, token) {
        Ok(report) => Ok(report),
        Err(err) => {
            let message = prompt::redact(&err.message, token);
            let _ = publish(&api, &event, token, &message, None, &config.git_host);
            Ok(failed(&message))
        }
    }
}

fn is_ignored_bot(event: &ParsedEvent, ignored: &[String]) -> bool {
    if !event.is_comment() {
        return false;
    }
    event.comment_author.as_deref().is_some_and(|author| {
        ignored
            .iter()
            .any(|bot| author.eq_ignore_ascii_case(bot.trim()))
    })
}

fn duplicate_run<H: Http>(
    api: &GithubApi<'_, H>,
    event: &ParsedEvent,
    run_id: &str,
) -> Result<Option<String>> {
    let marker = crate::prompt::dedup_marker(event, run_id);
    let exists = if let Some(number) = event.number {
        api.comment_contains(&event.owner, &event.repo, number, &marker)?
    } else if event.is_repo_automation() && event.run_id.is_some() {
        let branch = super::branch::stable_branch(event);
        api.find_pull_request(
            &event.owner,
            &event.repo,
            &branch,
            &api.default_branch(&event.owner, &event.repo)?,
        )?
        .is_some()
    } else {
        false
    };
    if exists {
        return Ok(Some(
            "这次事件已经处理过（找到 Blora 触发标记），已跳过重复运行。".into(),
        ));
    }
    Ok(None)
}

fn dry_run<H: Http>(
    config: &Config,
    http: &H,
    event: &ParsedEvent,
    trigger: &Trigger,
) -> Result<Report> {
    let loaded = if let Some(token) = config.token.as_deref().filter(|token| !token.is_empty()) {
        let api = GithubApi::new(http, token, &config.api_base);
        load_context(&api, event)?
    } else {
        from_payload(event)
    };
    let prompt = build_prompt(config, http, event, trigger, &loaded)?;
    Ok(report(Status::DryRun, &prompt, &prompt, None, None, false))
}

fn work<H: Http, R: Repo, A: AgentDriver>(
    config: &Config,
    http: &H,
    repo: &R,
    agent: &A,
    api: &GithubApi<'_, H>,
    event: &ParsedEvent,
    trigger: &Trigger,
    token: &str,
) -> Result<Report> {
    let loaded = load_context(api, event)?;
    let prepared = prepare_branch(api, repo, event, loaded.pull.as_ref(), config, token)?;
    let baseline = repo.snapshot()?;
    let prompt = build_prompt(config, http, event, trigger, &loaded)?;
    let title = session_title(event);
    let response = agent.run(&super::AgentRequest {
        workspace: &config.workspace,
        title: &title,
        prompt: &prompt,
        permission: &config.permission,
        provider: &config.provider,
        model: &config.model,
        max_turns: config.max_turns.max(1),
        read_only: false,
    })?;
    if let Some(path) = &config.session_export_path {
        if let Err(err) = agent.export(&response.session_id, path) {
            eprintln!("导出会话失败：{}", prompt::redact(&err.message, token));
        }
    }
    let reply = if response.text.trim().is_empty() {
        "Blora Agent 没有产生文字回复。".to_string()
    } else {
        response.text
    };
    let after = repo.snapshot()?;
    let (note, pushed, pr_number) = preserve_edits(
        api, repo, agent, config, &baseline, &after, &prepared, &loaded, event, &reply,
    )?;
    let comment = prompt::assemble_comment_with_pr(
        &reply,
        &note,
        &event.owner,
        &event.repo,
        &config.git_host,
        &config.run_id,
        pr_number,
    );
    let comment = prompt::append_dedup_marker(&comment, event, &config.run_id);
    let comment = prompt::redact(&comment, token);
    let outcome = publish(api, event, token, &comment, pr_number, &config.git_host);
    if event.is_repo_automation() {
        println!("{comment}");
    }
    if let Some(error) = outcome.error {
        eprintln!(
            "评论没有发到 GitHub：{}",
            prompt::redact(&error.message, token)
        );
    }
    Ok(report(
        Status::Completed,
        &comment,
        &prompt,
        Some(response.session_id),
        Some(prepared.branch),
        pushed,
    ))
}
