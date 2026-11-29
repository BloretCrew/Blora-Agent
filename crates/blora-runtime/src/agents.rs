// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::time::{Duration, Instant};

use blora_events::{
    KnownPayload, SubagentCompleted, SubagentFailed, SubagentMessage, SubagentSpawned,
};
use blora_storage::{AgentRecord, CreateSession};
use blora_types::{AgentId, BloraError, CancelToken, Mode, Result, SessionId};
use chrono::Utc;
use serde_json::Value;

use crate::config::HomeMode;
use crate::coordinator::{RunOptions, Runtime};

pub const MAX_SUBAGENT_DEPTH: u32 = 2;
pub const MAX_RUNNING_CHILDREN: u32 = 3;
pub const SUBAGENT_TURNS: u32 = 6;

struct PreparedSubagent {
    agent_id: AgentId,
    child_session: SessionId,
    child_options: RunOptions,
    child_prompt: String,
    role: String,
    cancel: CancelToken,
    handoff: Option<String>,
}

impl Runtime {
    pub fn session_depth(&self, session_id: &SessionId) -> Result<u32> {
        let mut depth = 0;
        let mut current = self.store.session_parent(session_id)?;
        while let Some(parent) = current {
            depth += 1;
            if depth > 8 {
                break;
            }
            current = self.store.session_parent(&parent)?;
        }
        Ok(depth)
    }

    /// Recover children whose owner process died; terminal transition and parent event are atomic.
    pub fn reconcile_stale_agents(&self) -> Result<usize> {
        let mut count = 0;
        for agent in self.store.list_running_agents()? {
            if self
                .subagent_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&agent.id)
                || agent.owner_pid.is_some_and(process_is_alive)
            {
                continue;
            }
            let projection = self.show_session(&agent.child_session_id).ok();
            let state = projection
                .as_ref()
                .and_then(|p| p.runs.last())
                .map(|r| r.status);
            let (status, fallback) = match state {
                Some(blora_types::RunStatus::Completed) => ("completed", "completed"),
                Some(blora_types::RunStatus::Cancelled) => ("cancelled", "cancelled"),
                Some(blora_types::RunStatus::Failed) => ("failed", "failed"),
                _ => ("failed", "interrupted"),
            };
            let summary = agent
                .summary
                .clone()
                .or_else(|| {
                    projection.as_ref().and_then(|p| {
                        p.transcript.iter().rev().find_map(|item| match item {
                            blora_session::TranscriptItem::Assistant { text, .. } => {
                                Some(text.clone())
                            }
                            _ => None,
                        })
                    })
                })
                .unwrap_or_else(|| fallback.to_owned());
            let (input_tokens, output_tokens, turns) = projection
                .as_ref()
                .map(|p| {
                    (
                        p.input_tokens,
                        p.output_tokens,
                        p.transcript
                            .iter()
                            .filter(|i| {
                                matches!(i, blora_session::TranscriptItem::Assistant { .. })
                            })
                            .count() as u32,
                    )
                })
                .unwrap_or_default();
            let payload = if status == "completed" {
                KnownPayload::SubagentCompleted(SubagentCompleted {
                    agent_id: agent.id.clone(),
                    summary: Some(summary.clone()),
                    input_tokens,
                    output_tokens,
                    turns,
                })
            } else {
                KnownPayload::SubagentFailed(SubagentFailed {
                    agent_id: agent.id.clone(),
                    error: summary.clone(),
                })
            };
            if self.store.finish_agent_with_event(
                &agent.id,
                status,
                Some(&summary),
                payload,
                Utc::now(),
            )? {
                count += 1;
            }
        }
        Ok(count)
    }

    pub fn drain_cancel_requests(&self) -> Result<usize> {
        let mut count = 0;
        for agent in self.store.list_cancel_requested_agents()? {
            if let Some(token) = self
                .subagent_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&agent.id)
                .cloned()
            {
                token.cancel();
                count += 1;
            }
        }
        Ok(count)
    }

    pub fn list_subagents(&self, session_id: &SessionId) -> Result<Vec<AgentRecord>> {
        self.store.list_agents(session_id)
    }

    pub fn get_subagent(&self, agent_id: &AgentId) -> Result<AgentRecord> {
        self.store.get_agent(agent_id)
    }

    fn prepare_subagent(
        &self,
        parent_session: &SessionId,
        role: &str,
        prompt: &str,
        options: &RunOptions,
        parent_cancel: &CancelToken,
    ) -> Result<PreparedSubagent> {
        if prompt.trim().is_empty() {
            return Err(BloraError::Other(
                "subagent prompt must not be empty".to_owned(),
            ));
        }
        let role = normalize_role(role);
        let depth = self.session_depth(parent_session)? + 1;
        if depth > MAX_SUBAGENT_DEPTH {
            return Err(BloraError::Policy(format!(
                "subagent depth {depth} exceeds {MAX_SUBAGENT_DEPTH}"
            )));
        }
        self.reconcile_stale_agents()?;
        let parent = self
            .show_session(parent_session)?
            .session
            .ok_or_else(|| BloraError::SessionNotFound(parent_session.to_string()))?;
        let role_spec = resolve_role(
            &parent.workspace_path,
            &role,
            &self.config.home,
            self.config.inherit_env,
        );
        let child_session = self.create_session(CreateSession {
            title: Some(format!("subagent:{role}")),
            workspace_path: parent.workspace_path.clone(),
            mode: if parent.mode == Mode::Imagine {
                Mode::Code
            } else {
                parent.mode
            },
            parent_session_id: Some(parent_session.clone()),
        })?;
        let agent_id = AgentId::generate();
        let record = AgentRecord {
            id: agent_id.clone(),
            parent_session_id: parent_session.clone(),
            child_session_id: child_session.clone(),
            role: role.clone(),
            depth,
            status: "running".to_owned(),
            budget_turns: role_spec.budget,
            summary: None,
            summary_delivered: false,
            owner_pid: Some(std::process::id()),
            cancel_requested: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        if !self
            .store
            .try_insert_running_agent(&record, MAX_RUNNING_CHILDREN)?
        {
            let _ = self.archive_session(&child_session);
            return Err(BloraError::Policy(format!(
                "too many running subagents ({MAX_RUNNING_CHILDREN}/{MAX_RUNNING_CHILDREN})"
            )));
        }
        let token = parent_cancel.child();
        self.subagent_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(agent_id.clone(), token.clone());
        self.subagent_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                child_session.clone(),
                (parent_session.clone(), role.clone()),
            );
        self.emit(
            parent_session,
            None,
            None,
            KnownPayload::SubagentSpawned(SubagentSpawned {
                agent_id: agent_id.clone(),
                role: role.clone(),
                child_session_id: Some(child_session.clone()),
                prompt: Some(prompt.to_owned()),
                depth,
            }),
        )?;
        let child_options = RunOptions {
            model: options.model.clone(),
            mock: options.mock,
            auto_approve: options.auto_approve && !role_spec.read_only,
            interactive: options.interactive,
            can_ask: false,
            max_turns: role_spec.budget,
            provider: options.provider.clone(),
            read_only: role_spec.read_only,
            worktree: false,
            passport_user_token: options.passport_user_token.clone(),
            permission: if role_spec.read_only {
                Some(blora_policy::PermissionMode::Plan)
            } else {
                options.permission
            },
            attachments: Vec::new(),
            output_schema: None,
        };
        Ok(PreparedSubagent {
            agent_id,
            child_session: child_session.clone(),
            child_options,
            child_prompt: subagent_brief(
                &role,
                &role_spec.duty,
                prompt,
                depth < MAX_SUBAGENT_DEPTH,
            ),
            role: role.clone(),
            cancel: token,
            handoff: None,
        })
    }

    fn finish_subagent(
        &self,
        prepared: PreparedSubagent,
        result: Result<blora_types::RunId>,
    ) -> Result<String> {
        let PreparedSubagent {
            agent_id,
            child_session,
            role,
            cancel,
            handoff,
            ..
        } = prepared;
        let control = self.store.get_agent(&agent_id).ok();
        let projection = self.show_session(&child_session).ok();
        let run_status = projection
            .as_ref()
            .and_then(|p| p.runs.last())
            .map(|r| r.status);
        let cancelled = child_was_cancelled(
            run_status,
            cancel.is_cancelled(),
            control.as_ref().map(|agent| agent.status.as_str()),
        );
        let last = projection.as_ref().and_then(|p| {
            p.transcript.iter().rev().find_map(|item| match item {
                blora_session::TranscriptItem::Assistant { text, .. } => Some(text.clone()),
                _ => None,
            })
        });
        let summary = handoff
            .or(last)
            .unwrap_or_else(|| "subagent finished without text".to_owned());
        let (input_tokens, output_tokens, turns) = projection
            .as_ref()
            .map(|p| {
                (
                    p.input_tokens,
                    p.output_tokens,
                    p.transcript
                        .iter()
                        .filter(|i| matches!(i, blora_session::TranscriptItem::Assistant { .. }))
                        .count() as u32,
                )
            })
            .unwrap_or_default();
        let failed_error = result.as_ref().err().map(ToString::to_string);
        let (status, payload, output) = if cancelled {
            (
                "cancelled",
                KnownPayload::SubagentFailed(SubagentFailed {
                    agent_id: agent_id.clone(),
                    error: "cancelled".to_owned(),
                }),
                "cancelled".to_owned(),
            )
        } else if failed_error.is_none() {
            (
                "completed",
                KnownPayload::SubagentCompleted(SubagentCompleted {
                    agent_id: agent_id.clone(),
                    summary: Some(summary.clone()),
                    input_tokens,
                    output_tokens,
                    turns,
                }),
                summary.clone(),
            )
        } else {
            let error = failed_error.unwrap_or_else(|| "subagent failed".to_owned());
            (
                "failed",
                KnownPayload::SubagentFailed(SubagentFailed {
                    agent_id: agent_id.clone(),
                    error: error.clone(),
                }),
                error,
            )
        };
        let _ = self.store.finish_agent_with_event(
            &agent_id,
            status,
            Some(&output),
            payload,
            Utc::now(),
        )?;
        self.subagent_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&agent_id);
        self.subagent_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&child_session);
        self.subagent_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&child_session);
        Ok(format!(
            "<subagent role=\"{role}\" status=\"{status}\" turns=\"{turns}\" tokens=\"{}\">\n{output}\n</subagent>",
            input_tokens + output_tokens
        ))
    }

    pub fn spawn_subagent(
        &self,
        parent_session: &SessionId,
        role: &str,
        prompt: &str,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<String> {
        let prepared = self.prepare_subagent(parent_session, role, prompt, options, cancel)?;
        let result = self.run_child_cancellable(&prepared);
        self.finish_subagent(prepared, result)
    }

    fn run_child_cancellable(&self, prepared: &PreparedSubagent) -> Result<blora_types::RunId> {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let store = self.store.clone();
        let id = prepared.agent_id.clone();
        let token = prepared.cancel.clone();
        let watcher = std::thread::spawn(move || {
            loop {
                match stop_rx.recv_timeout(Duration::from_millis(250)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if store.agent_cancel_requested(&id).unwrap_or(false) {
                            token.cancel();
                            return;
                        }
                    }
                    _ => return,
                }
            }
        });
        let result = self.run(
            &prepared.child_session,
            &prepared.child_prompt,
            &prepared.cancel,
            &prepared.child_options,
        );
        drop(stop_tx);
        let _ = watcher.join();
        result
    }

    /// Start a child agent on its own thread and return its agent id immediately.
    pub fn spawn_subagent_background(
        &self,
        parent_session: &SessionId,
        role: &str,
        prompt: &str,
        options: &RunOptions,
    ) -> Result<String> {
        self.spawn_subagent_background_cancellable(
            parent_session,
            role,
            prompt,
            options,
            &CancelToken::new(),
        )
    }

    fn spawn_subagent_background_cancellable(
        &self,
        parent_session: &SessionId,
        role: &str,
        prompt: &str,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<String> {
        let prepared = self.prepare_subagent(parent_session, role, prompt, options, cancel)?;
        self.launch_prepared(prepared)
    }

    fn launch_prepared(&self, prepared: PreparedSubagent) -> Result<String> {
        let agent_id = prepared.agent_id.clone();
        let runtime = self.clone();
        std::thread::spawn(move || {
            let result = runtime.run_child_cancellable(&prepared);
            let _ = runtime.finish_subagent(prepared, result);
        });
        Ok(agent_id.to_string())
    }

    /// Resume a finished subagent with a new prompt, reusing its child session.
    pub fn resume_subagent(
        &self,
        agent_id: &AgentId,
        prompt: &str,
        options: &RunOptions,
    ) -> Result<String> {
        if prompt.trim().is_empty() {
            return Err(BloraError::Other(
                "subagent resume needs a prompt".to_owned(),
            ));
        }
        let agent = self.store.get_agent(agent_id)?;
        if agent.status == "running" {
            return Err(BloraError::Other(format!(
                "subagent {agent_id} is still running"
            )));
        }
        let parent = self
            .show_session(&agent.parent_session_id)?
            .session
            .ok_or_else(|| BloraError::SessionNotFound(agent.parent_session_id.to_string()))?;
        let role_spec = resolve_role(
            &parent.workspace_path,
            &agent.role,
            &self.config.home,
            self.config.inherit_env,
        );
        let budget = role_spec.budget;
        let read_only = role_spec.read_only;
        let child_options = RunOptions {
            model: options.model.clone(),
            mock: options.mock,
            auto_approve: options.auto_approve && !read_only,
            interactive: options.interactive,
            can_ask: false,
            max_turns: budget,
            provider: options.provider.clone(),
            read_only,
            worktree: false,
            passport_user_token: options.passport_user_token.clone(),
            permission: if read_only {
                Some(blora_policy::PermissionMode::Plan)
            } else {
                options.permission
            },
            attachments: Vec::new(),
            output_schema: None,
        };
        let token = CancelToken::new();
        let prepared = PreparedSubagent {
            agent_id: agent.id.clone(),
            child_session: agent.child_session_id.clone(),
            child_prompt: subagent_brief(
                &agent.role,
                &role_spec.duty,
                prompt,
                agent.depth < MAX_SUBAGENT_DEPTH,
            ),
            child_options,
            role: agent.role.clone(),
            cancel: token.clone(),
            handoff: None,
        };
        if !self
            .store
            .resume_agent_if_terminal(agent_id, std::process::id(), Utc::now())?
        {
            return Err(BloraError::Other(format!(
                "subagent {agent_id} changed state before resume"
            )));
        }
        self.subagent_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                agent.child_session_id.clone(),
                (agent.parent_session_id.clone(), agent.role.clone()),
            );
        self.subagent_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(agent.id.clone(), prepared.cancel.clone());
        self.launch_prepared(prepared)
    }

    /// Completed subagent summaries that the parent has not seen yet.
    pub fn pending_subagent_summaries(
        &self,
        parent_session: &SessionId,
    ) -> Result<Vec<(AgentId, String, String)>> {
        let mut out = Vec::new();
        for agent in self.list_subagents(parent_session)? {
            if agent.status == "completed" && !agent.summary_delivered {
                if let Some(summary) = agent.summary.clone() {
                    self.store.mark_agent_delivered(&agent.id)?;
                    out.push((agent.id, agent.role, summary));
                }
            }
        }
        Ok(out)
    }

    /// Mark a running subagent as cancelled and signal its run to stop.
    pub(crate) fn record_subagent_handoff(
        &self,
        session_id: &SessionId,
        args: &Value,
    ) -> Result<String> {
        let summary = args
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if summary.is_empty() {
            return Err(BloraError::Other("handoff needs summary".to_owned()));
        }
        let files = args
            .get("files")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let text = if files.is_empty() {
            summary.to_owned()
        } else {
            format!("{summary}\n\nfiles:\n{files}")
        };
        if self.store.session_parent(session_id)?.is_some() {
            self.subagent_handoffs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(session_id.clone(), text.clone());
        }
        Ok(format!(
            "HANDOFF recorded. Stop calling tools and confirm you are done.\n{text}"
        ))
    }

    pub(crate) fn relay_subagent_progress(&self, child: &SessionId, text: &str) -> Result<()> {
        let text: String = text.trim().chars().take(400).collect();
        if text.is_empty() {
            return Ok(());
        }
        let Some(agent) = self.store.agent_for_child_session(child)? else {
            return Ok(());
        };
        if agent.status != "running" {
            return Ok(());
        }
        self.emit(
            &agent.parent_session_id,
            None,
            None,
            KnownPayload::SubagentMessage(SubagentMessage {
                agent_id: agent.id,
                text,
            }),
        )
    }

    pub fn cancel_subagent(&self, agent_id: &AgentId) -> Result<()> {
        let agent = self.store.get_agent(agent_id)?;
        if agent.status != "running" {
            return Ok(());
        }
        let local = self
            .subagent_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(agent_id)
            .cloned();
        if let Some(token) = local {
            token.cancel();
            return Ok(());
        }
        if self.store.request_agent_cancel(agent_id)? {
            return Ok(());
        }
        self.reconcile_stale_agents()?;
        Ok(())
    }

    /// Queue a steering message for a running subagent. It is delivered as the
    /// next user turn in the child session.
    pub fn steer_subagent(&self, agent_id: &AgentId, message: &str) -> Result<()> {
        let agent = self.store.get_agent(agent_id)?;
        if agent.status != "running" {
            return Err(BloraError::Other(format!(
                "subagent {agent_id} is not running"
            )));
        }
        self.queue_steer(&agent.child_session_id, message)
    }

    /// Wait for a subagent to leave `running`, up to `timeout`.
    pub fn wait_subagent(&self, agent_id: &AgentId, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let agent = self.store.get_agent(agent_id)?;
            if agent.status != "running" {
                return Ok(format!(
                    "{} {} {}",
                    agent.id,
                    agent.status,
                    agent.summary.unwrap_or_default()
                ));
            }
            if Instant::now() >= deadline {
                return Ok(format!("{} still running (timeout)", agent.id));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn subagent_tool(
        &self,
        session_id: &SessionId,
        run_id: &blora_types::RunId,
        turn_id: &blora_types::TurnId,
        arguments: &Value,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<String> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("subagent needs action".to_owned()))?;
        let agent_id = arguments
            .get("agent_id")
            .and_then(Value::as_str)
            .map(AgentId::parse)
            .transpose()?;
        match action {
            "spawn" => {
                let role = arguments
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("worker");
                let prompt = arguments
                    .get("prompt")
                    .and_then(Value::as_str)
                    .filter(|prompt| !prompt.trim().is_empty())
                    .ok_or_else(|| BloraError::Other("subagent spawn needs prompt".to_owned()))?;
                let background = arguments
                    .get("background")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if background {
                    self.spawn_subagent_background_cancellable(
                        session_id, role, prompt, options, cancel,
                    )
                    .map(|id| format!("spawned subagent {id} in background"))
                } else {
                    self.spawn_subagent(session_id, role, prompt, options, cancel)
                }
            }
            "list" => {
                let agents = self.list_subagents(session_id)?;
                if agents.is_empty() {
                    return Ok("(no subagents)".to_owned());
                }
                Ok(agents
                    .iter()
                    .map(format_agent)
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "send" => {
                let id = require_agent_id(agent_id)?;
                let message = arguments
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|message| !message.trim().is_empty())
                    .ok_or_else(|| BloraError::Other("subagent send needs message".to_owned()))?;
                self.steer_subagent(&id, message)?;
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::SubagentMessage(SubagentMessage {
                        agent_id: id.clone(),
                        text: message.to_owned(),
                    }),
                )?;
                Ok(format!("sent message to {id}"))
            }
            "wait" => {
                let id = require_agent_id(agent_id)?;
                let timeout = arguments
                    .get("timeout_seconds")
                    .and_then(Value::as_u64)
                    .map_or(60, |value| value.clamp(1, 600));
                self.wait_subagent(&id, Duration::from_secs(timeout))
            }
            "resume" => {
                let id = require_agent_id(agent_id)?;
                let prompt = arguments
                    .get("prompt")
                    .and_then(Value::as_str)
                    .filter(|prompt| !prompt.trim().is_empty())
                    .ok_or_else(|| BloraError::Other("subagent resume needs prompt".to_owned()))?;
                self.resume_subagent(&id, prompt, options)
                    .map(|id| format!("resumed subagent {id}"))
            }
            "close" => {
                let id = require_agent_id(agent_id)?;
                self.cancel_subagent(&id)?;
                Ok(format!("closed {id}"))
            }
            "status" => {
                let id = require_agent_id(agent_id)?;
                Ok(format_agent(&self.get_subagent(&id)?))
            }
            other => Err(BloraError::Other(format!(
                "unknown subagent action: {other}"
            ))),
        }
    }
}

fn require_agent_id(id: Option<AgentId>) -> Result<AgentId> {
    id.ok_or_else(|| BloraError::Other("subagent action needs agent_id".to_owned()))
}

fn format_agent(agent: &AgentRecord) -> String {
    format!(
        "{}  {}  {}  turns {}/{}  {}",
        agent.id,
        agent.role,
        agent.status,
        agent.budget_turns,
        agent.depth,
        agent.summary.as_deref().unwrap_or("")
    )
}

/// Task text for a child agent. The child cannot see the parent conversation,
/// so the brief states its role, limits, and the expected final report.
fn subagent_brief(role: &str, duty: &str, prompt: &str, can_spawn: bool) -> String {
    let mut out = format!("[subagent:{role}] {duty}\n");
    out.push_str(
        "Your turn budget is small: work efficiently, use parallel read-only calls, and stop when the task is done.\n",
    );
    if !can_spawn {
        out.push_str("Do not spawn another subagent.\n");
    }
    out.push_str(
        "Finish with a final message for the parent agent: the result first, then key evidence (paths, commands, outputs), files changed if any, and open questions. The parent only sees that final message.\n\n<task>\n",
    );
    out.push_str(prompt.trim());
    out.push_str("\n</task>");
    out
}

struct RoleSpec {
    duty: String,
    budget: u32,
    read_only: bool,
}

fn normalize_role(role: &str) -> String {
    let role = role.trim();
    if !role.is_empty()
        && role.len() <= 64
        && role
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        role.to_owned()
    } else {
        "worker".to_owned()
    }
}

fn resolve_role(workspace: &str, role: &str, home: &HomeMode, inherit_env: bool) -> RoleSpec {
    let builtin = match role {
        "research" => Some((
            "You are a read-only research subagent. Investigate with read_file, list_dir, glob, search, and git tools. Do not edit files. Back every finding with a path:line reference or the command output it came from.",
            6,
            true,
        )),
        "review" => Some((
            "You are a read-only review subagent. Inspect the code or change described below. Report concrete problems ordered by severity (bug, risk, style), each with a path:line reference and a suggested fix. Say so if you find nothing significant.",
            6,
            true,
        )),
        "plan" => Some((
            "You are a read-only planning subagent. Study the relevant code, then produce an ordered implementation plan: steps, files to touch, risks, and how to verify each step. Do not edit files.",
            4,
            true,
        )),
        "code" => Some((
            "You are an implementation subagent. Make the change described below, following the existing conventions. Run the most relevant build or test command to verify it.",
            8,
            false,
        )),
        _ => None,
    };
    if let Some((duty, budget, read_only)) = builtin {
        return RoleSpec {
            duty: duty.to_owned(),
            budget,
            read_only,
        };
    }
    let home = match home {
        HomeMode::Explicit(path) => Some(path.clone()),
        HomeMode::EnvironmentDefault if inherit_env => std::env::var_os("BLORA_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| dirs::home_dir().map(|path| path.join(".blora"))),
        _ => None,
    };
    let workspace_roles = std::path::Path::new(workspace).join(".blora/agents");
    for dir in std::iter::once(workspace_roles).chain(home.map(|path| path.join("agents"))) {
        for path in [
            dir.join(format!("{role}.md")),
            dir.join(role).join("AGENT.md"),
        ] {
            if let Ok(text) = std::fs::read_to_string(path) {
                return parse_role_text(&text);
            }
        }
    }
    RoleSpec {
        duty: "You are a subagent working on one self-contained task for a parent agent."
            .to_owned(),
        budget: SUBAGENT_TURNS,
        read_only: false,
    }
}

fn parse_role_text(text: &str) -> RoleSpec {
    let mut budget = SUBAGENT_TURNS;
    let mut read_only = false;
    let mut body = text.trim();
    if let Some(rest) = text.trim_start().strip_prefix("---") {
        if let Some((front, tail)) = rest.split_once("\n---") {
            for line in front.lines() {
                if let Some((key, value)) = line.split_once(':') {
                    match key.trim() {
                        "budget" | "turns" => {
                            if let Ok(n) = value.trim().parse::<u32>() {
                                budget = n.clamp(1, 40);
                            }
                        }
                        "readonly" | "read_only" => {
                            read_only = matches!(value.trim(), "true" | "yes" | "1")
                        }
                        _ => {}
                    }
                }
            }
            body = tail.trim();
        }
    }
    RoleSpec {
        duty: body.to_owned(),
        budget,
        read_only,
    }
}

fn child_was_cancelled(
    status: Option<blora_types::RunStatus>,
    token: bool,
    agent: Option<&str>,
) -> bool {
    match status {
        Some(blora_types::RunStatus::Cancelled) => true,
        Some(blora_types::RunStatus::Completed | blora_types::RunStatus::Failed) => false,
        _ => token || agent == Some("cancelled"),
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;

    #[test]
    fn child_token_observes_parent_without_cancelling_parent() {
        let parent = CancelToken::new();
        let child = parent.child();
        assert!(!child.is_cancelled());
        child.cancel();
        assert!(child.is_cancelled());
        assert!(!parent.is_cancelled());
        let child = parent.child();
        parent.cancel();
        assert!(child.is_cancelled());
    }
}

fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_subagent_reuses_child_session_and_completes() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let workspace = tempfile::tempdir().unwrap();
        let parent = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: workspace.path().to_string_lossy().into_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let options = RunOptions {
            mock: true,
            auto_approve: true,
            ..RunOptions::default()
        };
        let _ = runtime
            .spawn_subagent(
                &parent,
                "worker",
                "initial task",
                &options,
                &CancelToken::new(),
            )
            .unwrap();
        let agent = runtime.list_subagents(&parent).unwrap().remove(0);
        assert_eq!(agent.status, "completed");
        let id = agent.id.clone();
        let child_session = agent.child_session_id.clone();
        runtime
            .resume_subagent(&id, "continue task", &options)
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let resumed = runtime.get_subagent(&id).unwrap();
            if resumed.status != "running" {
                assert_eq!(resumed.status, "completed");
                assert_eq!(resumed.child_session_id, child_session);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "resume did not finish"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn resume_rejects_running_child_and_empty_prompt() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let workspace = tempfile::tempdir().unwrap();
        let parent = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: workspace.path().to_string_lossy().into_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let options = RunOptions {
            mock: true,
            ..RunOptions::default()
        };
        let prepared = runtime
            .prepare_subagent(
                &parent,
                "worker",
                "initial task",
                &options,
                &CancelToken::new(),
            )
            .unwrap();
        let id = runtime.list_subagents(&parent).unwrap().remove(0).id;
        assert!(runtime.resume_subagent(&id, "again", &options).is_err());
        assert!(runtime.resume_subagent(&id, "  ", &options).is_err());
        assert_eq!(runtime.get_subagent(&id).unwrap().status, "running");
        drop(prepared);
    }

    #[test]
    fn stale_agent_reconciliation_is_idempotent_and_emits_failure() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let parent = runtime
            .create_session(CreateSession {
                title: Some("parent".into()),
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = runtime
            .create_session(CreateSession {
                title: Some("child".into()),
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let id = AgentId::generate();
        let now = Utc::now();
        runtime
            .store
            .insert_agent(&AgentRecord {
                id: id.clone(),
                parent_session_id: parent.clone(),
                child_session_id: child,
                role: "worker".into(),
                depth: 1,
                status: "running".into(),
                budget_turns: SUBAGENT_TURNS,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        runtime
            .append_event(
                &parent,
                None,
                KnownPayload::SubagentSpawned(SubagentSpawned {
                    agent_id: id.clone(),
                    role: "worker".into(),
                    child_session_id: None,
                    prompt: Some("work".into()),
                    depth: 1,
                }),
            )
            .unwrap();
        assert_eq!(runtime.reconcile_stale_agents().unwrap(), 1);
        assert_eq!(
            runtime.get_subagent(&id).unwrap().summary.as_deref(),
            Some("interrupted")
        );
        assert_eq!(runtime.reconcile_stale_agents().unwrap(), 0);
    }

    #[test]
    fn child_handoff_and_progress_are_reported_to_parent() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let parent = runtime
            .create_session(CreateSession {
                title: Some("parent".into()),
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = runtime
            .create_session(CreateSession {
                title: Some("child".into()),
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let id = AgentId::generate();
        let now = Utc::now();
        runtime
            .store
            .insert_agent(&AgentRecord {
                id: id.clone(),
                parent_session_id: parent.clone(),
                child_session_id: child.clone(),
                role: "worker".into(),
                depth: 1,
                status: "running".into(),
                budget_turns: 6,
                summary: None,
                summary_delivered: false,
                owner_pid: Some(std::process::id()),
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        runtime
            .append_event(
                &parent,
                None,
                KnownPayload::SubagentSpawned(SubagentSpawned {
                    agent_id: id.clone(),
                    role: "worker".into(),
                    child_session_id: Some(child.clone()),
                    prompt: None,
                    depth: 1,
                }),
            )
            .unwrap();
        runtime
            .subagent_owners
            .lock()
            .unwrap()
            .insert(child.clone(), (parent.clone(), "worker".into()));
        runtime
            .record_subagent_handoff(
                &child,
                &serde_json::json!({"summary":"report","files":"a.rs"}),
            )
            .unwrap();
        runtime
            .relay_subagent_progress(&child, "progress update")
            .unwrap();
        let events = runtime.events(&parent).unwrap();
        assert!(events.iter().any(|e| e.event_type == "subagent.message"));
        assert!(
            runtime
                .subagent_handoffs
                .lock()
                .unwrap()
                .get(&child)
                .unwrap()
                .contains("files:")
        );
    }

    #[test]
    fn custom_role_frontmatter_sets_duty_budget_and_readonly() {
        let role = parse_role_text(
            "---\nreadonly: true\nbudget: 5\n---\nInspect reports without edits.\n",
        );
        assert!(role.read_only);
        assert_eq!(role.budget, 5);
        assert_eq!(role.duty, "Inspect reports without edits.");
    }

    #[test]
    fn custom_role_directory_precedes_explicit_home_and_respects_disabled_home() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let home_file = home.path().join("agents/custom.md");
        std::fs::create_dir_all(home_file.parent().unwrap()).unwrap();
        std::fs::write(&home_file, "home role").unwrap();
        let workspace_str = workspace.path().to_str().unwrap();
        let explicit = HomeMode::Explicit(home.path().to_path_buf());
        assert_eq!(
            resolve_role(workspace_str, "custom", &explicit, false).duty,
            "home role"
        );
        assert_ne!(
            resolve_role(workspace_str, "custom", &HomeMode::Disabled, false).duty,
            "home role"
        );
        let local_file = workspace.path().join(".blora/agents/custom/AGENT.md");
        std::fs::create_dir_all(local_file.parent().unwrap()).unwrap();
        std::fs::write(local_file, "workspace role").unwrap();
        assert_eq!(
            resolve_role(workspace_str, "custom", &explicit, false).duty,
            "workspace role"
        );
    }

    #[test]
    fn invalid_role_name_cannot_escape_agent_directory() {
        assert_eq!(normalize_role("../outside"), "worker");
        assert_eq!(normalize_role("review"), "review");
    }

    #[test]
    fn brief_states_role_task_and_report_contract() {
        let brief = subagent_brief(
            "review",
            "ordered by severity",
            "  check the parser  ",
            true,
        );
        assert!(brief.starts_with("[subagent:review]"));
        assert!(brief.contains("ordered by severity"));
        assert!(brief.contains("<task>\ncheck the parser\n</task>"));
        assert!(brief.contains("The parent only sees that final message"));
        assert!(!brief.contains("Do not spawn"));
        assert!(
            subagent_brief("code", "code duty", "x", false)
                .contains("Do not spawn another subagent.")
        );
        assert!(
            subagent_brief("other", "self-contained task", "x", true)
                .contains("self-contained task")
        );
    }
}
