// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(test)]
use blora_events::SubagentSpawned;
use blora_events::{KnownPayload, SubagentCompleted, SubagentFailed, SubagentMessage};
use blora_storage::{AgentAdmission, AgentCancelRequest, AgentRecord, CreateSession};
use blora_types::{AgentId, BloraError, CancelToken, Mode, Result, RunId, SessionId};
use chrono::Utc;
use serde_json::Value;

#[cfg(test)]
use crate::coordinator::SubagentSpawnFault;
use crate::coordinator::{RunOptions, Runtime};
mod cancellation;
mod lifecycle;
mod roles;
pub(super) mod summary;
use cancellation::child_was_cancelled;
use roles::{child_run_options, format_agent, normalize_role, resolve_role, subagent_brief};
use summary::summarize_for_parent;

pub const MAX_SUBAGENT_DEPTH: u32 = 2;
pub const MAX_RUNNING_CHILDREN: u32 = 3;
pub const SUBAGENT_TURNS: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentCancel {
    Requested,
    AlreadyRequested,
    AlreadyTerminal,
}

#[derive(Clone, Debug)]
pub struct SubagentDetails {
    pub agent_id: AgentId,
    pub parent_session_id: SessionId,
    pub child_session_id: SessionId,
    pub role: String,
    pub status: String,
    pub summary: Option<String>,
    pub depth: u32,
    pub duration_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub turns: u32,
    pub progress: Option<String>,
    pub cancel_requested: bool,
    pub owner_online: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SubagentMetricsSnapshot {
    pub spawn_count: u64,
    pub spawn_latency_total_ms: u64,
    pub spawn_refusals: u64,
    pub running_count: u64,
    pub cancel_requests: u64,
    pub cancel_latency_total_ms: u64,
    pub resume_count: u64,
    pub summary_truncations: u64,
}

#[derive(Debug, Default)]
pub(crate) struct SubagentMetrics {
    spawn_count: AtomicU64,
    spawn_latency_total_ms: AtomicU64,
    spawn_refusals: AtomicU64,
    running_count: AtomicU64,
    cancel_requests: AtomicU64,
    cancel_latency_total_ms: AtomicU64,
    resume_count: AtomicU64,
    summary_truncations: AtomicU64,
}

impl SubagentMetrics {
    fn snapshot(&self) -> SubagentMetricsSnapshot {
        SubagentMetricsSnapshot {
            spawn_count: self.spawn_count.load(Ordering::Relaxed),
            spawn_latency_total_ms: self.spawn_latency_total_ms.load(Ordering::Relaxed),
            spawn_refusals: self.spawn_refusals.load(Ordering::Relaxed),
            running_count: self.running_count.load(Ordering::Relaxed),
            cancel_requests: self.cancel_requests.load(Ordering::Relaxed),
            cancel_latency_total_ms: self.cancel_latency_total_ms.load(Ordering::Relaxed),
            resume_count: self.resume_count.load(Ordering::Relaxed),
            summary_truncations: self.summary_truncations.load(Ordering::Relaxed),
        }
    }
}

impl From<SubagentCancel> for () {
    fn from(_: SubagentCancel) {}
}

struct PreparedSubagent {
    agent_id: AgentId,
    child_session: SessionId,
    child_run: RunId,
    child_options: RunOptions,
    child_prompt: String,
    role: String,
    cancel: CancelToken,
    shutdown: CancelToken,
}

impl Clone for PreparedSubagent {
    fn clone(&self) -> Self {
        Self {
            agent_id: self.agent_id.clone(),
            child_session: self.child_session.clone(),
            child_run: self.child_run.clone(),
            child_options: self.child_options.clone(),
            child_prompt: self.child_prompt.clone(),
            role: self.role.clone(),
            cancel: self.cancel.clone(),
            shutdown: self.shutdown.clone(),
        }
    }
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn manage_subagent_tool(
        &self,
        session_id: &SessionId,
        run_id: &blora_types::RunId,
        turn_id: &blora_types::TurnId,
        arguments: &Value,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<String> {
        self.subagent_tool(session_id, run_id, turn_id, arguments, options, cancel)
    }

    pub(crate) fn handoff_tool(&self, session_id: &SessionId, arguments: &Value) -> Result<String> {
        self.record_subagent_handoff(session_id, arguments)
    }

    pub(crate) fn delegate_tool(
        &self,
        session_id: &SessionId,
        arguments: &Value,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<String> {
        let prompt = arguments
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let role = arguments
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("worker");
        self.spawn_subagent(session_id, role, prompt, options, cancel)
    }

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

    pub fn list_subagents(&self, session_id: &SessionId) -> Result<Vec<AgentRecord>> {
        self.store.list_agents(session_id)
    }

    /// Safe subagent metadata for session APIs. The runtime is the only layer
    /// that joins agent rows with child projections.
    pub fn list_subagent_details(
        &self,
        session_id: &SessionId,
        status: Option<&str>,
        include_descendants: bool,
    ) -> Result<Vec<SubagentDetails>> {
        let mut parents = vec![session_id.clone()];
        if include_descendants {
            let mut index = 0;
            while index < parents.len() && parents.len() < 256 {
                let parent = parents[index].clone();
                index += 1;
                for agent in self.store.list_agents(&parent)? {
                    if !parents.contains(&agent.child_session_id) {
                        parents.push(agent.child_session_id);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for parent in parents {
            for agent in self.store.list_agents(&parent)? {
                if status.is_some_and(|status| agent.status != status) {
                    continue;
                }
                out.push(self.subagent_details(agent)?);
            }
        }
        out.sort_by_key(|agent| (agent.depth, agent.agent_id.to_string()));
        Ok(out)
    }

    pub fn subagent_metrics(&self) -> SubagentMetricsSnapshot {
        self.subagent_metrics.snapshot()
    }

    fn subagent_details(&self, agent: AgentRecord) -> Result<SubagentDetails> {
        let projection = self.show_session(&agent.child_session_id).ok();
        let input_tokens = projection
            .as_ref()
            .map_or(0, |projection| projection.input_tokens);
        let output_tokens = projection
            .as_ref()
            .map_or(0, |projection| projection.output_tokens);
        let turns = projection.as_ref().map_or(0, |projection| {
            u32::try_from(
                projection
                    .transcript
                    .iter()
                    .filter(|item| matches!(item, blora_session::TranscriptItem::Assistant { .. }))
                    .count(),
            )
            .unwrap_or(u32::MAX)
        });
        let view = self
            .show_session(&agent.parent_session_id)?
            .subagents
            .into_iter()
            .find(|item| item.id == agent.id);
        let started_at = view
            .as_ref()
            .and_then(|item| item.spawned_at)
            .unwrap_or(agent.created_at);
        let progress = view.and_then(|item| item.progress);
        let end = if agent.status == "running" {
            Utc::now()
        } else {
            agent.updated_at
        };
        Ok(SubagentDetails {
            agent_id: agent.id,
            parent_session_id: agent.parent_session_id,
            child_session_id: agent.child_session_id,
            role: agent.role,
            status: agent.status,
            summary: agent.summary,
            depth: agent.depth,
            duration_ms: (end - started_at).num_milliseconds().max(0) as u64,
            input_tokens,
            output_tokens,
            turns,
            progress,
            cancel_requested: agent.cancel_requested,
            owner_online: agent.owner_pid.is_some_and(lifecycle::process_is_alive),
        })
    }

    fn prepare_subagent(
        &self,
        parent_session: &SessionId,
        role: &str,
        prompt: &str,
        options: &RunOptions,
        parent_cancel: &CancelToken,
    ) -> Result<PreparedSubagent> {
        let spawn_started = Instant::now();
        if self.subagent_shutdown.is_cancelled() {
            self.subagent_metrics
                .spawn_refusals
                .fetch_add(1, Ordering::Relaxed);
            return Err(BloraError::Cancelled);
        }
        if prompt.trim().is_empty() {
            self.subagent_metrics
                .spawn_refusals
                .fetch_add(1, Ordering::Relaxed);
            return Err(BloraError::Other(
                "subagent prompt must not be empty".to_owned(),
            ));
        }
        let role = normalize_role(role);
        let depth = self.session_depth(parent_session)? + 1;
        if depth > MAX_SUBAGENT_DEPTH {
            self.subagent_metrics
                .spawn_refusals
                .fetch_add(1, Ordering::Relaxed);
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
        )?;
        let child_options = child_run_options(options, &role_spec, depth);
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
            workspace_read_only: child_options.read_only,
            summary: None,
            summary_delivered: false,
            owner_pid: Some(std::process::id()),
            cancel_requested: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let admission = {
            let _workers = self
                .subagent_workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.subagent_shutdown.is_cancelled() {
                Err(BloraError::Cancelled)
            } else {
                #[cfg(test)]
                let event_prompt = {
                    let mut fault = self
                        .subagent_spawn_fault
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *fault == SubagentSpawnFault::SpawnEvent {
                        *fault = SubagentSpawnFault::None;
                        None
                    } else {
                        Some(prompt)
                    }
                };
                #[cfg(not(test))]
                let event_prompt = Some(prompt);
                event_prompt
                    .ok_or_else(|| BloraError::Event("injected spawn event failure".to_owned()))
                    .and_then(|event_prompt| {
                        self.store.admit_spawned_agent(
                            &record,
                            MAX_RUNNING_CHILDREN,
                            self.config.limits.max_running_subagents.max(1),
                            event_prompt,
                        )
                    })
            }
        };
        let (admission, event) = match admission {
            Ok(admission) => admission,
            Err(error) => {
                self.subagent_metrics
                    .spawn_refusals
                    .fetch_add(1, Ordering::Relaxed);
                let _ = self.archive_session(&child_session);
                return Err(error);
            }
        };
        if !admission.is_admitted() {
            self.subagent_metrics
                .spawn_refusals
                .fetch_add(1, Ordering::Relaxed);
            let _ = self.archive_session(&child_session);
            return Err(admission_error(
                admission,
                self.config.limits.max_running_subagents,
            ));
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
        if let Some(event) = event {
            self.notify(&event);
        }
        self.subagent_metrics
            .spawn_count
            .fetch_add(1, Ordering::Relaxed);
        self.subagent_metrics
            .running_count
            .fetch_add(1, Ordering::Relaxed);
        self.subagent_metrics.spawn_latency_total_ms.fetch_add(
            u64::try_from(spawn_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        let can_delegate = child_options.role_tool_allowed("subagent")
            || child_options.role_tool_allowed("delegate");
        Ok(PreparedSubagent {
            agent_id,
            child_session: child_session.clone(),
            child_run: RunId::generate(),
            child_options,
            child_prompt: subagent_brief(&role, &role_spec.duty, prompt, can_delegate),
            role: role.clone(),
            cancel: token,
            shutdown: self.subagent_shutdown.clone(),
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
            child_run,
            role,
            cancel,
            child_options,
            ..
        } = prepared;
        let control = self.store.get_agent(&agent_id).ok();
        let projection = self.show_session(&child_session).ok();
        let run_status = projection
            .as_ref()
            .and_then(|p| p.runs.iter().find(|run| run.id == child_run))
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
        let handoff = self
            .subagent_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&child_session);
        let summary = handoff
            .or(last)
            .unwrap_or_else(|| "subagent finished without text".to_owned());
        let summary = self.summarize_parent_summary(
            &summary,
            self.config.limits.max_subagent_summary_chars,
            &child_session,
            child_options.passport_user_token.as_deref(),
        );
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
                    status: Some("cancelled".to_owned()),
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
            let error = self.summarize_parent_summary(
                &failed_error.unwrap_or_else(|| "subagent failed".to_owned()),
                self.config.limits.max_subagent_summary_chars,
                &child_session,
                child_options.passport_user_token.as_deref(),
            );
            (
                "failed",
                KnownPayload::SubagentFailed(SubagentFailed {
                    agent_id: agent_id.clone(),
                    error: error.clone(),
                    status: Some("failed".to_owned()),
                }),
                error,
            )
        };
        self.subagent_metrics
            .running_count
            .fetch_sub(1, Ordering::Relaxed);
        self.release_local_agent(&agent_id, &child_session);
        self.store.finish_agent_with_event(
            &agent_id,
            status,
            Some(&output),
            payload,
            Utc::now(),
            control.as_ref().map(|agent| agent.updated_at),
        )?;
        self.join_finished_subagents();
        Ok(format!(
            "<subagent role=\"{role}\" status=\"{status}\" workspace=\"shared\" turns=\"{turns}\" tokens=\"{}\">\n{output}\n</subagent>",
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
        let result = lifecycle::run_child_cancellable(self, &prepared);
        self.finish_subagent(prepared, result)
    }

    /// Start a child agent on its own thread and return its agent id immediately.
    pub fn spawn_subagent_background(
        &self,
        parent_session: &SessionId,
        role: &str,
        prompt: &str,
        options: &RunOptions,
    ) -> Result<String> {
        lifecycle::spawn_background_cancellable(
            self,
            parent_session,
            role,
            prompt,
            options,
            &CancelToken::new(),
        )
    }

    fn join_finished_subagents(&self) {
        let mut finished = {
            let mut workers = self
                .subagent_workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = workers
                .iter()
                .filter_map(|(id, worker)| worker.is_finished().then_some(id.clone()))
                .collect::<Vec<_>>();
            ids.into_iter()
                .filter_map(|id| workers.remove(&id))
                .collect::<Vec<_>>()
        };
        let mut retiring = self
            .subagent_retiring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut still_retiring = Vec::with_capacity(retiring.len());
        for worker in retiring.drain(..) {
            if worker.is_finished() {
                finished.push(worker);
            } else {
                still_retiring.push(worker);
            }
        }
        *retiring = still_retiring;
        drop(retiring);
        for worker in finished {
            if worker.join().is_err() {
                self.subagent_zombie
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    /// Resume a finished subagent with a new prompt, reusing its child session.
    pub fn resume_subagent(
        &self,
        agent_id: &AgentId,
        prompt: &str,
        options: &RunOptions,
    ) -> Result<String> {
        self.resume_subagent_with_run(agent_id, prompt, options)?;
        Ok(agent_id.to_string())
    }

    /// Schedule a new run in the existing child session and return its ID.
    pub fn resume_subagent_with_run(
        &self,
        agent_id: &AgentId,
        prompt: &str,
        options: &RunOptions,
    ) -> Result<RunId> {
        if self.subagent_shutdown.is_cancelled() {
            return Err(BloraError::Cancelled);
        }
        if prompt.trim().is_empty() {
            return Err(BloraError::Other(
                "subagent resume needs a prompt".to_owned(),
            ));
        }
        self.reconcile_stale_agents()?;
        let agent = self.store.get_agent(agent_id)?;
        if agent.status == "running" {
            return Err(BloraError::IllegalTransition {
                from: "running".to_owned(),
                to: "resumed".to_owned(),
            });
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
        )?;
        let mut child_options = child_run_options(options, &role_spec, agent.depth);
        if agent.workspace_read_only {
            child_options.read_only = true;
            child_options.auto_approve = false;
            child_options.permission = Some(blora_policy::PermissionMode::Plan);
        }
        let workspace_read_only = child_options.read_only;
        let token = CancelToken::new();
        let child_run = RunId::generate();
        let prepared = PreparedSubagent {
            agent_id: agent.id.clone(),
            child_session: agent.child_session_id.clone(),
            child_run: child_run.clone(),
            child_prompt: subagent_brief(
                &agent.role,
                &role_spec.duty,
                prompt,
                child_options.role_tool_allowed("subagent")
                    || child_options.role_tool_allowed("delegate"),
            ),
            child_options,
            role: agent.role.clone(),
            cancel: token.clone(),
            shutdown: self.subagent_shutdown.clone(),
        };
        let global_max = self.config.limits.max_running_subagents.max(1);
        let admission = {
            let _workers = self
                .subagent_workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.subagent_shutdown.is_cancelled() {
                return Err(BloraError::Cancelled);
            }
            self.store.admit_resumed_agent_if_terminal(
                agent_id,
                MAX_RUNNING_CHILDREN,
                global_max,
                std::process::id(),
                Utc::now(),
                workspace_read_only,
                Some((agent.updated_at, &child_run)),
            )?
        };
        if !admission.is_admitted() {
            self.subagent_metrics
                .spawn_refusals
                .fetch_add(1, Ordering::Relaxed);
            return Err(if admission == AgentAdmission::NotTerminal {
                BloraError::IllegalTransition {
                    from: "changed state".to_owned(),
                    to: "resumed".to_owned(),
                }
            } else {
                admission_error(admission, global_max)
            });
        }
        self.subagent_metrics
            .resume_count
            .fetch_add(1, Ordering::Relaxed);
        self.subagent_metrics
            .running_count
            .fetch_add(1, Ordering::Relaxed);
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
        self.launch_background_subagent(prepared)?;
        Ok(child_run)
    }

    fn launch_background_subagent(&self, prepared: PreparedSubagent) -> Result<String> {
        let launch = lifecycle::launch_prepared(self, prepared.clone());
        if let Err(error) = launch {
            self.release_local_agent(&prepared.agent_id, &prepared.child_session);
            self.subagent_metrics
                .running_count
                .fetch_sub(1, Ordering::Relaxed);
            self.store.finish_agent_with_event(
                &prepared.agent_id,
                "failed",
                Some("background launch failed"),
                KnownPayload::SubagentFailed(SubagentFailed {
                    agent_id: prepared.agent_id.clone(),
                    error: "background launch failed".to_owned(),
                    status: Some("failed".to_owned()),
                }),
                Utc::now(),
                None,
            )?;
            return Err(error);
        }
        launch
    }

    /// Peek at completed subagent summaries awaiting delivery to the parent.
    pub fn pending_subagent_summaries(
        &self,
        parent_session: &SessionId,
    ) -> Result<Vec<(AgentId, String, String)>> {
        Ok(self
            .undelivered_subagents(parent_session)?
            .into_iter()
            .filter_map(|agent| Some((agent.id, agent.role, agent.summary?)))
            .collect())
    }

    pub(crate) fn undelivered_subagents(
        &self,
        parent_session: &SessionId,
    ) -> Result<Vec<AgentRecord>> {
        Ok(self
            .list_subagents(parent_session)?
            .into_iter()
            .filter(|agent| {
                agent.status == "completed" && !agent.summary_delivered && agent.summary.is_some()
            })
            .collect())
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
        let text = self.redact_subagent_text(text, None);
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
        let _: () = self.request_subagent_cancel(agent_id)?.into();
        Ok(())
    }

    /// Request cancellation without claiming the worker has already stopped.
    pub fn request_subagent_cancel(&self, agent_id: &AgentId) -> Result<SubagentCancel> {
        self.request_subagent_cancel_with_owner(agent_id)
            .map(|(outcome, _)| outcome)
    }

    /// Request cancellation and report whether the recorded worker process is alive.
    pub fn request_subagent_cancel_with_owner(
        &self,
        agent_id: &AgentId,
    ) -> Result<(SubagentCancel, bool)> {
        let local = self
            .subagent_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(agent_id)
            .cloned();
        let (requested, owner_pid) = self.store.request_agent_cancel_status(agent_id)?;
        let outcome = match requested {
            AgentCancelRequest::Requested => SubagentCancel::Requested,
            AgentCancelRequest::AlreadyRequested => SubagentCancel::AlreadyRequested,
            AgentCancelRequest::AlreadyTerminal => SubagentCancel::AlreadyTerminal,
            AgentCancelRequest::NotFound => {
                return Err(BloraError::AgentNotFound(agent_id.to_string()));
            }
        };
        if matches!(
            outcome,
            SubagentCancel::Requested | SubagentCancel::AlreadyRequested
        ) && let Some(token) = local
        {
            token.cancel();
        }
        if outcome == SubagentCancel::Requested {
            self.subagent_metrics
                .cancel_requests
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok((outcome, owner_pid.is_some_and(lifecycle::process_is_alive)))
    }

    fn summarize_parent_summary(
        &self,
        text: &str,
        max_chars: usize,
        child_session: &SessionId,
        passport_token: Option<&str>,
    ) -> String {
        let text = self.redact_subagent_text(text, passport_token);
        let bounded = summarize_for_parent(&text, max_chars, child_session);
        if bounded.chars().count() < text.trim().chars().count() {
            self.subagent_metrics
                .summary_truncations
                .fetch_add(1, Ordering::Relaxed);
        }
        bounded
    }

    fn redact_subagent_text(&self, text: &str, passport_token: Option<&str>) -> String {
        let provider_keys = [
            "BLORA_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
        ]
        .into_iter()
        .filter(|_| self.config.inherit_env)
        .filter_map(|name| std::env::var(name).ok());
        summary::redact_credentials(text, provider_keys.chain(passport_token.map(str::to_owned)))
    }

    pub(crate) fn record_summary_truncation(&self) {
        self.subagent_metrics
            .summary_truncations
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn release_local_agent(&self, agent_id: &AgentId, child_session: &SessionId) {
        self.subagent_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(agent_id);
        self.subagent_handoffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(child_session);
        self.subagent_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(child_session);
    }

    /// Queue a steering message for a running subagent. It is delivered as the
    /// next user turn in the child session.
    pub fn steer_subagent(&self, agent_id: &AgentId, message: &str) -> Result<()> {
        self.queue_subagent_steer(agent_id, message)?
            .ok_or_else(|| {
                BloraError::Other(format!("subagent {agent_id} is not accepting messages"))
            })?;
        Ok(())
    }

    pub fn queue_subagent_steer(&self, agent_id: &AgentId, message: &str) -> Result<Option<i64>> {
        let message = message.trim();
        if message.is_empty() {
            return Err(BloraError::Other(
                "steering message must not be empty".to_owned(),
            ));
        }
        self.store.queue_agent_steer(agent_id, message)
    }

    /// Wait for a subagent to leave `running`, up to `timeout`.
    pub fn wait_subagent(&self, agent_id: &AgentId, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let agent = self.store.get_agent(agent_id)?;
            if agent.status != "running" {
                return Ok(format!(
                    "{} {} (shared workspace) {}",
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
        if let Some(id) = agent_id.as_ref()
            && !matches!(action, "spawn" | "list")
            && self.get_subagent(id)?.parent_session_id != *session_id
        {
            return Err(BloraError::Policy(format!(
                "subagent {id} is not a child of this session"
            )));
        }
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
                    let prepared =
                        self.prepare_subagent(session_id, role, prompt, options, cancel)?;
                    let child = prepared.child_session.clone();
                    let id = self.launch_background_subagent(prepared)?;
                    Ok(format!(
                        "spawned subagent {id} in background (session {child}, shared workspace)"
                    ))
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
                let status = match self.request_subagent_cancel(&id)? {
                    SubagentCancel::Requested => "cancellation requested",
                    SubagentCancel::AlreadyRequested => "cancellation already requested",
                    SubagentCancel::AlreadyTerminal => "already terminal",
                };
                Ok(format!("subagent {id}: {status}"))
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

fn admission_error(admission: AgentAdmission, global_max: u32) -> BloraError {
    match admission {
        AgentAdmission::ParentCapacity => BloraError::AgentCapacity(format!(
            "too many running subagents for this parent ({MAX_RUNNING_CHILDREN}/{MAX_RUNNING_CHILDREN})"
        )),
        AgentAdmission::GlobalCapacity => BloraError::AgentCapacity(format!(
            "runtime subagent capacity exhausted ({global_max}/{global_max})"
        )),
        AgentAdmission::WorkspaceBusy => BloraError::Policy(
            "a writable subagent is already running in this shared workspace".to_owned(),
        ),
        AgentAdmission::NotTerminal => {
            BloraError::Other("subagent changed state before admission".to_owned())
        }
        AgentAdmission::Admitted => {
            BloraError::Other("subagent admission unexpectedly refused".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_subagent_reuses_child_session_and_completes() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        crate::test_support::install(
            &runtime,
            std::sync::Arc::new(blora_model_test::ScriptedProvider::new()),
        );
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
        let child_run = runtime
            .resume_subagent_with_run(&id, "continue task", &options)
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
        let events = runtime.events(&parent).unwrap();
        let resume_index = events
            .iter()
            .position(|event| event.event_type == "subagent.resumed")
            .expect("resume must publish a canonical event");
        assert_eq!(
            events[resume_index].payload["child_run_id"],
            child_run.as_str()
        );
        let child_projection = runtime.show_session(&child_session).unwrap();
        assert_eq!(child_projection.runs.last().unwrap().id, child_run);
        let during_resume = blora_session::rebuild(&events[..=resume_index]).unwrap();
        assert_eq!(during_resume.subagents[0].status, "running");
        assert_eq!(during_resume.subagents[0].summary, None);
        assert_eq!(
            during_resume.subagents[0].child_session_id,
            Some(child_session)
        );
        assert_eq!(
            blora_session::rebuild(&events).unwrap().subagents[0].status,
            "completed"
        );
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
    fn spawn_event_failure_rolls_back_agent_and_archives_child() {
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
        *runtime.subagent_spawn_fault.lock().unwrap() = SubagentSpawnFault::SpawnEvent;
        let error = runtime
            .spawn_subagent(
                &parent,
                "worker",
                "must roll back",
                &RunOptions {
                    ..RunOptions::default()
                },
                &CancelToken::new(),
            )
            .unwrap_err();
        assert!(error.to_string().contains("injected spawn event failure"));
        assert!(runtime.list_subagents(&parent).unwrap().is_empty());
        assert!(runtime.subagent_cancels.lock().unwrap().is_empty());
        assert!(runtime.subagent_owners.lock().unwrap().is_empty());
        let child = runtime
            .list_sessions()
            .unwrap()
            .into_iter()
            .find(|session| session.title.as_deref() == Some("subagent:worker"))
            .expect("child session remains discoverable for archive audit");
        assert_eq!(child.status, blora_types::SessionStatus::Archived);
    }

    #[test]
    fn thread_launch_failure_records_one_terminal_event_and_releases_admission() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        crate::test_support::install(
            &runtime,
            std::sync::Arc::new(blora_model_test::ScriptedProvider::new()),
        );
        let parent = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        *runtime.subagent_spawn_fault.lock().unwrap() = SubagentSpawnFault::WorkerLaunch;
        let options = RunOptions {
            ..RunOptions::default()
        };
        let error = runtime
            .spawn_subagent_background(&parent, "worker", "launch failure", &options)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("injected subagent thread launch failure")
        );
        assert!(runtime.subagent_workers.lock().unwrap().is_empty());
        assert!(runtime.subagent_owners.lock().unwrap().is_empty());
        let failed = runtime.list_subagents(&parent).unwrap().remove(0);
        assert_eq!(failed.status, "failed");
        assert_eq!(
            runtime.show_session(&parent).unwrap().subagents[0].status,
            "failed"
        );
        assert_eq!(
            runtime
                .events(&parent)
                .unwrap()
                .iter()
                .filter(|event| event.event_type == "subagent.failed")
                .count(),
            1
        );
        assert!(
            runtime
                .events(&failed.child_session_id)
                .unwrap()
                .iter()
                .all(|event| event.event_type != "run.created")
        );
        let id = AgentId::parse(
            runtime
                .spawn_subagent_background(&parent, "worker", "retry", &options)
                .unwrap(),
        )
        .unwrap();
        assert!(
            runtime
                .wait_subagent(&id, Duration::from_secs(5))
                .unwrap()
                .contains("completed")
        );
    }

    #[test]
    fn background_worker_panic_becomes_failed_terminal_agent() {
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
        *runtime.subagent_spawn_fault.lock().unwrap() = SubagentSpawnFault::WorkerPanic;
        let id = AgentId::parse(
            runtime
                .spawn_subagent_background(
                    &parent,
                    "worker",
                    "panic test",
                    &RunOptions {
                        ..RunOptions::default()
                    },
                )
                .unwrap(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let agent = runtime.get_subagent(&id).unwrap();
            if agent.status != "running" {
                assert_eq!(agent.status, "failed");
                assert!(
                    agent
                        .summary
                        .as_deref()
                        .is_some_and(|summary| summary.starts_with("subagent worker panicked"))
                );
                assert!(
                    agent.summary.as_deref().is_some_and(
                        |summary| summary.contains(&agent.child_session_id.to_string())
                    )
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "panic did not reach terminal state"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(runtime.subagent_cancels.lock().unwrap().is_empty());
        assert!(runtime.subagent_owners.lock().unwrap().is_empty());
        let stopped = runtime.request_subagent_shutdown();
        assert_eq!(stopped, 0);
        await_subagent_shutdown(&runtime);
        assert!(runtime.subagent_workers.lock().unwrap().is_empty());
    }

    #[test]
    fn global_capacity_is_shared_across_parent_sessions() {
        let mut config = crate::RuntimeConfig::legacy();
        config.limits.max_running_subagents = 1;
        let runtime = Runtime::with_config(
            blora_storage::SqliteStore::open_in_memory().unwrap(),
            config,
        );
        let workspace = tempfile::tempdir().unwrap();
        let workspace = workspace.path().to_string_lossy().into_owned();
        let first = runtime
            .create_session(CreateSession {
                title: Some("first".into()),
                workspace_path: workspace.clone(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let second = runtime
            .create_session(CreateSession {
                title: Some("second".into()),
                workspace_path: workspace,
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let options = RunOptions {
            ..RunOptions::default()
        };
        let held = runtime
            .prepare_subagent(&first, "worker", "hold slot", &options, &CancelToken::new())
            .unwrap();
        let error_result: Result<PreparedSubagent> = runtime.prepare_subagent(
            &second,
            "worker",
            "must be rejected",
            &options,
            &CancelToken::new(),
        );
        let error = error_result
            .err()
            .expect("global cap must reject second parent");
        assert!(
            error
                .to_string()
                .contains("runtime subagent capacity exhausted")
        );
        assert_eq!(runtime.list_subagents(&first).unwrap().len(), 1);
        assert!(runtime.list_subagents(&second).unwrap().is_empty());
        assert_eq!(runtime.store.list_running_agents().unwrap().len(), 1);
        drop(held);
    }

    #[test]
    fn shutdown_cancels_background_worker_and_is_idempotent() {
        struct WaitForShutdown;
        impl blora_model::Provider for WaitForShutdown {
            fn name(&self) -> &str {
                "scripted"
            }

            fn complete(
                &self,
                _request: &blora_model::CompletionRequest,
                cancel: &CancelToken,
                _on_event: &mut dyn FnMut(blora_model::StreamEvent) -> Result<()>,
            ) -> Result<blora_model::Completion> {
                while !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(BloraError::Cancelled)
            }
        }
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
        *runtime.test_provider.lock().unwrap() = Some(std::sync::Arc::new(WaitForShutdown));
        let id = AgentId::parse(
            runtime
                .spawn_subagent_background(
                    &parent,
                    "code",
                    "wait",
                    &RunOptions {
                        auto_approve: true,
                        ..RunOptions::default()
                    },
                )
                .unwrap(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime.get_subagent(&id).unwrap().status != "running" {
            assert!(Instant::now() < deadline, "worker did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(runtime.request_subagent_shutdown(), 1);
        await_subagent_shutdown(&runtime);
        assert_eq!(runtime.get_subagent(&id).unwrap().status, "cancelled");
        assert_eq!(runtime.subagent_metrics().running_count, 0);
        assert_eq!(runtime.request_subagent_shutdown(), 0);
        assert!(
            runtime
                .prepare_subagent(
                    &parent,
                    "worker",
                    "after shutdown",
                    &RunOptions {
                        auto_approve: true,
                        ..RunOptions::default()
                    },
                    &CancelToken::new(),
                )
                .is_err()
        );
    }

    #[test]
    fn shutdown_after_admission_refuses_background_registration() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let parent = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let prepared = runtime
            .prepare_subagent(
                &parent,
                "worker",
                "stop before registration",
                &RunOptions::default(),
                &CancelToken::new(),
            )
            .unwrap();
        let id = prepared.agent_id.clone();
        assert_eq!(runtime.request_subagent_shutdown(), 1);
        assert!(runtime.subagent_shutdown_pending().unwrap());
        assert!(matches!(
            runtime.launch_background_subagent(prepared),
            Err(BloraError::Cancelled)
        ));
        assert!(runtime.subagent_workers.lock().unwrap().is_empty());
        assert_eq!(runtime.subagent_metrics().running_count, 0);
        assert_eq!(runtime.get_subagent(&id).unwrap().status, "failed");
        assert_eq!(
            runtime.show_session(&parent).unwrap().subagents[0].status,
            "failed"
        );
        assert!(!runtime.subagent_shutdown_pending().unwrap());
    }

    fn await_subagent_shutdown(runtime: &Runtime) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime.subagent_shutdown_pending().unwrap() {
            assert!(Instant::now() < deadline, "subagents did not stop");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn shutdown_retains_a_worker_until_its_provider_returns() {
        struct BlockedProvider {
            entered: std::sync::mpsc::Sender<()>,
            release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        }

        impl blora_model::Provider for BlockedProvider {
            fn name(&self) -> &str {
                "scripted"
            }

            fn complete(
                &self,
                _request: &blora_model::CompletionRequest,
                cancel: &CancelToken,
                _on_event: &mut dyn FnMut(blora_model::StreamEvent) -> Result<()>,
            ) -> Result<blora_model::Completion> {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
                assert!(cancel.is_cancelled());
                Err(BloraError::Cancelled)
            }
        }

        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let workspace = tempfile::tempdir().unwrap();
        let parent = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: workspace.path().display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *runtime.test_provider.lock().unwrap() = Some(std::sync::Arc::new(BlockedProvider {
            entered: entered_tx,
            release: std::sync::Mutex::new(release_rx),
        }));
        let id = AgentId::parse(
            runtime
                .spawn_subagent_background(
                    &parent,
                    "worker",
                    "wait for provider release",
                    &RunOptions {
                        ..RunOptions::default()
                    },
                )
                .unwrap(),
        )
        .unwrap();
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(runtime.request_subagent_shutdown(), 1);
        assert!(runtime.subagent_shutdown_pending().unwrap());
        assert_eq!(runtime.get_subagent(&id).unwrap().status, "running");
        assert_eq!(runtime.subagent_workers.lock().unwrap().len(), 1);
        assert_eq!(
            runtime.request_subagent_cancel(&id).unwrap(),
            SubagentCancel::Requested
        );
        assert_eq!(
            runtime.request_subagent_cancel(&id).unwrap(),
            SubagentCancel::AlreadyRequested
        );
        assert!(runtime.get_subagent(&id).unwrap().cancel_requested);
        release_tx.send(()).unwrap();
        await_subagent_shutdown(&runtime);
        assert_eq!(runtime.get_subagent(&id).unwrap().status, "cancelled");
        assert_eq!(
            runtime.show_session(&parent).unwrap().subagents[0].status,
            "cancelled"
        );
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
                workspace_read_only: false,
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
        assert_eq!(runtime.get_subagent(&id).unwrap().status, "interrupted");
        assert_eq!(
            runtime.show_session(&parent).unwrap().subagents[0].status,
            "interrupted"
        );
        assert_eq!(runtime.subagent_metrics().running_count, 0);
        assert!(
            runtime
                .get_subagent(&id)
                .unwrap()
                .summary
                .as_deref()
                .is_some_and(|summary| summary.starts_with("interrupted"))
        );
        assert_eq!(runtime.reconcile_stale_agents().unwrap(), 0);
        let event = runtime
            .events(&parent)
            .unwrap()
            .into_iter()
            .rev()
            .find(|event| event.event_type == "subagent.failed")
            .unwrap();
        let child_session = runtime.get_subagent(&id).unwrap().child_session_id;
        assert!(
            event.payload["error"]
                .as_str()
                .unwrap()
                .contains(&format!("child session {child_session}"))
        );
    }

    #[test]
    fn crash_before_resumed_run_starts_does_not_reuse_old_completion() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        crate::test_support::install(
            &runtime,
            std::sync::Arc::new(blora_model_test::ScriptedProvider::new()),
        );
        let workspace = tempfile::tempdir().unwrap();
        let parent = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: workspace.path().display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime
            .spawn_subagent(
                &parent,
                "research",
                "initial task",
                &RunOptions {
                    ..RunOptions::default()
                },
                &CancelToken::new(),
            )
            .unwrap();
        let agent = runtime.list_subagents(&parent).unwrap().remove(0);
        let reserved_run = RunId::generate();
        assert_eq!(
            runtime
                .store
                .admit_resumed_agent_if_terminal(
                    &agent.id,
                    3,
                    8,
                    0,
                    Utc::now(),
                    true,
                    Some((agent.updated_at, &reserved_run)),
                )
                .unwrap(),
            AgentAdmission::Admitted
        );
        let other_run = runtime
            .run(
                &agent.child_session_id,
                "independent child session run",
                &CancelToken::new(),
                &RunOptions {
                    ..RunOptions::default()
                },
            )
            .unwrap();
        assert_ne!(other_run, reserved_run);
        assert_eq!(
            runtime.show_session(&parent).unwrap().subagents[0].status,
            "running"
        );
        assert_eq!(runtime.reconcile_stale_agents().unwrap(), 1);
        assert_eq!(
            runtime.show_session(&parent).unwrap().subagents[0].status,
            "interrupted"
        );
    }

    #[test]
    fn restart_inherits_resumed_child_terminal_state_from_durable_events() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("state.sqlite");
        let parent;
        let child;
        let agent_id = AgentId::generate();
        let run_id = RunId::generate();
        {
            let runtime = Runtime::new(blora_storage::SqliteStore::open(&database).unwrap());
            parent = runtime
                .create_session(CreateSession {
                    title: Some("crash-recovery-parent".into()),
                    workspace_path: dir.path().display().to_string(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            child = runtime
                .create_session(CreateSession {
                    title: Some("crash-recovery-child".into()),
                    workspace_path: dir.path().display().to_string(),
                    mode: Mode::Code,
                    parent_session_id: Some(parent.clone()),
                })
                .unwrap();
            runtime
                .append_event(
                    &parent,
                    None,
                    KnownPayload::SubagentSpawned(SubagentSpawned {
                        agent_id: agent_id.clone(),
                        role: "worker".into(),
                        child_session_id: Some(child.clone()),
                        prompt: None,
                        depth: 1,
                    }),
                )
                .unwrap();
            runtime
                .append_event(
                    &parent,
                    None,
                    KnownPayload::SubagentResumed(blora_events::SubagentResumed {
                        agent_id: agent_id.clone(),
                        child_run_id: Some(run_id.clone()),
                    }),
                )
                .unwrap();
            runtime
                .append_event(
                    &child,
                    Some(&run_id),
                    KnownPayload::RunCreated(blora_events::RunCreated {
                        mode: Mode::Code,
                        model: None,
                        permission_mode: None,
                    }),
                )
                .unwrap();
            runtime
                .append_event(
                    &child,
                    Some(&run_id),
                    KnownPayload::RunCancelled(blora_events::RunCancelled {
                        reason: Some("user cancelled".into()),
                    }),
                )
                .unwrap();
            let now = Utc::now();
            runtime
                .store
                .insert_agent(&AgentRecord {
                    id: agent_id.clone(),
                    parent_session_id: parent.clone(),
                    child_session_id: child.clone(),
                    role: "worker".into(),
                    depth: 1,
                    status: "running".into(),
                    budget_turns: SUBAGENT_TURNS,
                    workspace_read_only: false,
                    summary: None,
                    summary_delivered: false,
                    owner_pid: None,
                    cancel_requested: false,
                    created_at: now,
                    updated_at: now,
                })
                .unwrap();
        }

        let recovered = Runtime::new(blora_storage::SqliteStore::open(&database).unwrap());
        assert_eq!(recovered.reconcile_stale_agents().unwrap(), 1);
        let agent = recovered.get_subagent(&agent_id).unwrap();
        assert_eq!(agent.status, "cancelled");
        let summary = agent.summary.as_deref().unwrap();
        assert!(summary.starts_with("cancelled"));
        assert!(summary.contains(&format!("child session {child}")));
        assert_eq!(
            recovered.show_session(&parent).unwrap().subagents[0].status,
            "cancelled"
        );
        assert_eq!(recovered.reconcile_stale_agents().unwrap(), 0);
    }

    #[test]
    fn subagent_details_filter_and_aggregate_without_exposing_prompt() {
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
                status: "completed".into(),
                budget_turns: 6,
                workspace_read_only: false,
                summary: Some("safe summary".into()),
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now + chrono::Duration::milliseconds(25),
            })
            .unwrap();
        let details = runtime.list_subagent_details(&parent, None, false).unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].agent_id, id);
        assert_eq!(details[0].duration_ms, 25);
        assert_eq!(details[0].progress, None);
        assert!(
            runtime
                .list_subagent_details(&parent, Some("running"), false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            runtime
                .list_subagent_details(&parent, Some("completed"), false)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn subagent_metrics_count_refusal_cancel_and_summary_truncation() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let parent = runtime
            .create_session(CreateSession {
                title: Some("parent".into()),
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        assert!(
            runtime
                .prepare_subagent(
                    &parent,
                    "worker",
                    "",
                    &RunOptions::default(),
                    &CancelToken::new()
                )
                .is_err()
        );
        let metrics = runtime.subagent_metrics();
        assert_eq!(metrics.spawn_refusals, 1);
        assert_eq!(metrics.spawn_count, 0);
        runtime.record_summary_truncation();
        assert_eq!(runtime.subagent_metrics().summary_truncations, 1);
    }

    #[test]
    fn parent_handoff_keeps_files_and_redacts_the_child_completion_credential() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let parent = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: ".".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let credential = "test-only-passport-credential";
        let options = RunOptions {
            passport_user_token: Some(credential.to_owned()),
            ..RunOptions::default()
        };
        let prepared = runtime
            .prepare_subagent(
                &parent,
                "research",
                "handoff test",
                &options,
                &CancelToken::new(),
            )
            .unwrap();
        runtime
            .record_subagent_handoff(
                &prepared.child_session,
                &serde_json::json!({
                    "summary": format!("Reviewed with {credential}"),
                    "files": "src/lib.rs",
                }),
            )
            .unwrap();
        let output = runtime
            .finish_subagent(prepared, Ok(blora_types::RunId::generate()))
            .unwrap();
        assert!(output.contains("Reviewed with [redacted]"));
        assert!(output.contains("src/lib.rs"));
        assert!(!output.contains(credential));
        let agent = runtime.list_subagents(&parent).unwrap().remove(0);
        assert!(agent.summary.as_deref().unwrap().contains("[redacted]"));
        let events = runtime.events(&parent).unwrap();
        let completion = events
            .iter()
            .find(|event| event.event_type == "subagent.completed")
            .unwrap();
        assert!(!completion.payload.to_string().contains(credential));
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
                workspace_read_only: false,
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
