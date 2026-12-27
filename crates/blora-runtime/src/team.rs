// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_events::{KnownPayload, NewEvent, TeamCreated, TeamTaskUpdated};
use blora_storage::{TeamColumnRecord, TeamRecord, TeamTaskRecord};
use blora_types::{
    AgentId, BloraError, CancelToken, Result, RunId, SessionId, TeamId, TeamTaskId, TurnId,
};
use chrono::Utc;
use serde_json::{Value, json};

use crate::agents::{canonical_workspace, same_workspace};
use crate::coordinator::{RunOptions, Runtime};

impl Runtime {
    pub(crate) fn team_task_completion_event(
        &self,
        agent_id: &AgentId,
        agent_session_id: &SessionId,
        agent_status: &str,
        result_summary: &str,
    ) -> Result<Option<(String, NewEvent)>> {
        let status = match agent_status {
            "completed" => "review",
            "cancelled" => "cancelled",
            "interrupted" => "interrupted",
            _ => "failed",
        };
        let Some(task) = self
            .store
            .get_team_task_for_agent(agent_id)?
            .filter(|task| {
                matches!(task.status.as_str(), "in_progress" | "review")
                    && task.dispatch_agent_id.as_ref() == Some(agent_id)
            })
        else {
            return Ok(None);
        };
        let parent_session = self.store.get_agent(agent_id)?.parent_session_id;
        let event_session = self
            .get_team(&task.team_id)?
            .and_then(|team| team.owner_session_id)
            .filter(|session| self.show_session(session).is_ok())
            .unwrap_or(parent_session);
        let event = NewEvent::new(
            event_session,
            KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                task_id: task.id,
                status: status.to_owned(),
                action: "worker_finished".to_owned(),
                agent_id: Some(agent_id.clone()),
                agent_session_id: Some(agent_session_id.clone()),
                attempt: Some(task.attempt),
                occurred_at: Some(Utc::now().to_rfc3339()),
                result_summary: Some(result_summary.chars().take(4000).collect()),
            }),
        );
        Ok(Some((status.to_owned(), event)))
    }

    pub fn list_teams(&self, workspace_path: &str) -> Result<Vec<TeamRecord>> {
        self.store.list_teams(workspace_path)
    }

    pub fn get_team(&self, team_id: &TeamId) -> Result<Option<TeamRecord>> {
        self.store.get_team(team_id)
    }

    pub fn team_board(
        &self,
        team_id: &TeamId,
    ) -> Result<(Vec<TeamColumnRecord>, Vec<TeamTaskRecord>)> {
        Ok((
            self.store.list_team_columns(team_id)?,
            self.store.list_team_tasks(team_id)?,
        ))
    }

    /// Broadcast a durable message from the team's leader session to each
    /// currently active dispatch. Per-recipient failures are returned without
    /// aborting delivery to other team members.
    pub fn broadcast_team_message(
        &self,
        team_id: &TeamId,
        sender_session: &SessionId,
        key: &str,
        kind: &str,
        correlation_id: Option<&str>,
        text: &str,
        delivery: &str,
        options: &RunOptions,
    ) -> Result<Vec<serde_json::Value>> {
        if key.trim().is_empty() || key.len() > 256 {
            return Err(BloraError::Other(
                "message key must be 1..=256 bytes".to_owned(),
            ));
        }
        let team = self
            .get_team(team_id)?
            .ok_or_else(|| BloraError::Other(format!("unknown team: {team_id}")))?;
        let sender = self.show_session(sender_session)?;
        let session = sender
            .session
            .ok_or_else(|| BloraError::SessionNotFound(sender_session.to_string()))?;
        if team.owner_session_id.as_ref() != Some(sender_session)
            || !same_workspace(&session.workspace_path, &team.workspace_path)
            || self
                .store
                .agent_for_child_session(sender_session)?
                .is_some()
            || sender.harness != blora_types::HarnessKind::Blora
        {
            return Err(BloraError::Policy(
                "team broadcast requires a leader session in the team's workspace".to_owned(),
            ));
        }
        let active = self
            .store
            .team_agent_ids(&canonical_workspace(&team.workspace_path))?
            .into_iter()
            .filter(|(candidate_team, _)| candidate_team == team_id)
            .map(|(_, agent)| agent)
            .collect::<std::collections::HashSet<_>>();
        let mut active = active.into_iter().collect::<Vec<_>>();
        let active_count = active.len();
        active.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        let mut outcomes = Vec::new();
        for agent_id in active {
            let recipient_key = format!("{key}:{agent_id}");
            if recipient_key.len() > 256 {
                outcomes.push(serde_json::json!({
                    "agent_id": agent_id,
                    "accepted": false,
                    "error": "per-recipient message key must be 1..=256 bytes"
                }));
                continue;
            }
            let expected_client_message_id =
                format!("agent-message:{sender_session}:{recipient_key}");
            let already_accepted = self
                .store
                .get_agent_message_by_client_id(&agent_id, &expected_client_message_id)?;
            if let Some(message) = already_accepted {
                let matches_request = message.sender_session_id.as_ref() == Some(sender_session)
                    && message.text == text
                    && message.message_kind.as_deref() == Some(kind)
                    && message.correlation_id.as_deref() == correlation_id
                    && message.message_team_id.as_ref() == Some(team_id)
                    && message.wake_requested == (delivery == "wake");
                if !matches_request {
                    outcomes.push(serde_json::json!({
                        "agent_id": agent_id,
                        "accepted": false,
                        "error": "agent message idempotency key conflict"
                    }));
                    continue;
                }
                outcomes.push(serde_json::json!({
                    "agent_id": agent_id, "accepted": true, "message_id": message.id, "status": message.status
                }));
                continue;
            }
            let result = self.send_structured_agent_message_with_team(
                sender_session,
                &agent_id,
                &recipient_key,
                kind,
                correlation_id,
                text,
                delivery,
                options,
                &CancelToken::new(),
                Some(team_id),
            );
            outcomes.push(match result {
                Ok(message) => serde_json::json!({
                    "agent_id": agent_id, "accepted": true, "message_id": message.id, "status": message.status
                }),
                Err(error) => serde_json::json!({
                    "agent_id": agent_id, "accepted": false, "error": error.to_string()
                }),
            });
        }
        if active_count == 0 {
            return Ok(Vec::new());
        }
        Ok(outcomes)
    }

    pub fn move_team_task(
        &self,
        team_id: &TeamId,
        task_id: &TeamTaskId,
        column_id: &str,
    ) -> Result<TeamTaskRecord> {
        let task = self.require_team_task(task_id)?;
        if &task.team_id != team_id {
            return Err(BloraError::Other(format!(
                "task {task_id} does not belong to team {team_id}"
            )));
        }
        let column = self
            .store
            .list_team_columns(team_id)?
            .into_iter()
            .find(|column| column.id == column_id)
            .ok_or_else(|| BloraError::Other(format!("unknown column: {column_id}")))?;
        let status = column.name.to_ascii_lowercase().replace(' ', "_");
        if let Some(session_id) = self.team_event_session(team_id)? {
            let event = team_task_event(
                session_id,
                task_id,
                &status,
                "move",
                None,
                None,
                Some(task.attempt),
                None,
            );
            if let Some(envelope) = self.store.set_team_task_status_with_event(
                task_id,
                &status,
                Some(column_id),
                None,
                None,
                None,
                event,
            )? {
                self.notify(&envelope);
            }
        } else {
            self.store
                .set_team_task_status(task_id, &status, Some(column_id), None, None, None)?;
        }
        self.require_team_task(task_id)
    }

    pub fn cancel_team_task(&self, team_id: &TeamId, task_id: &TeamTaskId) -> Result<bool> {
        let task = self.require_team_task(task_id)?;
        if &task.team_id != team_id {
            return Err(BloraError::Policy(
                "task does not belong to this team".to_owned(),
            ));
        }
        self.cancel_dispatched_agent(&task)?;
        let changed = if let Some(session_id) = self.team_event_session(team_id)? {
            let event = team_task_event(
                session_id,
                task_id,
                "cancelled",
                "cancel",
                task.dispatch_agent_id.clone(),
                task.dispatch_agent_id
                    .as_ref()
                    .and_then(|agent| self.store.get_agent(agent).ok())
                    .map(|agent| agent.child_session_id),
                Some(task.attempt),
                None,
            );
            if let Some(envelope) = self.store.cancel_team_task_with_event(task_id, event)? {
                self.notify(&envelope);
                true
            } else {
                false
            }
        } else {
            self.store.cancel_team_task(task_id)?
        };
        Ok(changed)
    }

    fn cancel_dispatched_agent(&self, task: &TeamTaskRecord) -> Result<()> {
        if let Some(agent) = task.dispatch_agent_id.as_ref()
            && self
                .store
                .get_agent(agent)
                .is_ok_and(|record| record.status == "running")
        {
            let _ = self.request_subagent_cancel(agent)?;
        }
        Ok(())
    }

    pub fn retry_team_task(&self, team_id: &TeamId, task_id: &TeamTaskId) -> Result<bool> {
        let task = self.require_team_task(task_id)?;
        if &task.team_id != team_id {
            return Err(BloraError::Policy(
                "task does not belong to this team".to_owned(),
            ));
        }
        let column = self.column_id_for(team_id, "ready");
        let changed = if let Some(session_id) = self.team_event_session(team_id)? {
            let event = team_task_event(
                session_id,
                task_id,
                "ready",
                "retry",
                None,
                None,
                Some(task.attempt),
                None,
            );
            if let Some(envelope) =
                self.store
                    .retry_team_task_with_event(task_id, column.as_deref(), event)?
            {
                self.notify(&envelope);
                true
            } else {
                false
            }
        } else {
            self.store.retry_team_task(task_id, column.as_deref())?
        };
        Ok(changed)
    }

    fn team_event_session(&self, team_id: &TeamId) -> Result<Option<SessionId>> {
        let Some(team) = self.get_team(team_id)? else {
            return Ok(None);
        };
        if let Some(owner_session_id) = team.owner_session_id {
            return Ok(self
                .show_session(&owner_session_id)?
                .session
                .map(|session| session.id));
        }
        let tasks = self.store.list_team_tasks(team_id)?;
        for task in tasks {
            if let Some(agent_id) = task.dispatch_agent_id
                && let Ok(agent) = self.store.get_agent(&agent_id)
                && same_workspace(
                    &self.session_workspace_path(&agent.parent_session_id)?,
                    &team.workspace_path,
                )
            {
                return Ok(Some(agent.parent_session_id));
            }
        }
        Ok(self
            .list_sessions()?
            .into_iter()
            .find(|session| {
                session.parent_session_id.is_none()
                    && same_workspace(&session.workspace_path, &team.workspace_path)
            })
            .map(|session| session.id))
    }

    pub fn reconcile_stale_team_dispatches(
        &self,
        stale_after: chrono::Duration,
    ) -> Result<Vec<(TeamTaskId, AgentId)>> {
        let stale_before = Utc::now() - stale_after;
        let stale = self.store.reconcile_stale_team_dispatches(stale_before)?;
        for (_, agent, _, _, _) in &stale {
            let record = self.store.get_agent(agent)?;
            if record.status == "running" {
                let _ = self.request_subagent_cancel(agent)?;
            }
        }
        Ok(stale
            .into_iter()
            .map(|(task, agent, _, _, _)| (task, agent))
            .collect())
    }

    pub(crate) fn team_tool(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        options: &RunOptions,
    ) -> Result<String> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("team needs action".to_owned()))?;
        let team_id = arguments
            .get("team_id")
            .and_then(Value::as_str)
            .map(TeamId::parse)
            .transpose()?;
        match action {
            "create" => {
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .ok_or_else(|| BloraError::Other("team create needs name".to_owned()))?;
                let workspace = self
                    .show_session(session_id)?
                    .session
                    .ok_or_else(|| BloraError::SessionNotFound(session_id.to_string()))?
                    .workspace_path;
                let id = TeamId::generate();
                let now = Utc::now();
                self.store.insert_team(&TeamRecord {
                    id: id.clone(),
                    owner_session_id: Some(session_id.clone()),
                    workspace_path: workspace.clone(),
                    name: name.to_owned(),
                    description: arguments
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    created_at: now,
                    updated_at: now,
                })?;
                for (position, name) in [
                    "Backlog",
                    "Ready",
                    "In Progress",
                    "Review",
                    "Blocked",
                    "Done",
                ]
                .iter()
                .enumerate()
                {
                    self.store.insert_team_column(&TeamColumnRecord {
                        id: format!("col_{}_{position}", id.as_str()),
                        team_id: id.clone(),
                        name: (*name).to_owned(),
                        position: position as i64,
                        wip_limit: None,
                    })?;
                }
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::TeamCreated(TeamCreated {
                        team_id: id.clone(),
                        name: name.to_owned(),
                    }),
                )?;
                Ok(format!("created team {id}"))
            }
            "list" => {
                let workspace = self
                    .show_session(session_id)?
                    .session
                    .ok_or_else(|| BloraError::SessionNotFound(session_id.to_string()))?
                    .workspace_path;
                let teams = self.store.list_teams(&workspace)?;
                if teams.is_empty() {
                    return Ok("(no teams)".to_owned());
                }
                Ok(teams
                    .iter()
                    .map(|team| format!("{}  {}", team.id, team.name))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "board" => {
                let team = self.require_team(team_id)?;
                let tasks = self.store.list_team_tasks(&team.id)?;
                let columns = self.store.list_team_columns(&team.id)?;
                if tasks.is_empty() {
                    return Ok(format!("team {} has no tasks", team.name));
                }
                if columns.is_empty() {
                    return Ok(tasks
                        .iter()
                        .map(format_team_task)
                        .collect::<Vec<_>>()
                        .join("\n"));
                }
                Ok(columns
                    .iter()
                    .map(|column| {
                        let items = tasks
                            .iter()
                            .filter(|task| {
                                task.column_id.as_deref() == Some(column.id.as_str())
                                    || (task.column_id.is_none()
                                        && status_matches_column(&task.status, &column.name))
                            })
                            .map(format_team_task)
                            .collect::<Vec<_>>();
                        format!("## {}\n{}", column.name, items.join("\n"))
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"))
            }
            "dispatch" => {
                let team = self.require_team(team_id)?;
                let event_session = self
                    .team_event_session(&team.id)?
                    .unwrap_or_else(|| session_id.clone());
                let tasks = self.store.list_team_tasks(&team.id)?;
                let limit = arguments
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(3, |value| value.clamp(1, 8) as usize);
                let mut dispatched = Vec::new();
                let mut skipped = Vec::new();
                let mut candidates = Vec::new();
                for task in tasks.iter().filter(|task| task.status == "ready") {
                    match self.ensure_dependencies_done(task) {
                        Ok(()) => candidates.push(task.clone()),
                        Err(error) => skipped.push(format!("{} skipped: {error}", task.id)),
                    }
                }
                for task in candidates {
                    if dispatched.len() >= limit {
                        break;
                    }
                    let column = self.column_id_for(&task.team_id, "in_progress");
                    if !self
                        .store
                        .claim_team_task(&task.id, None, column.as_deref())?
                    {
                        continue;
                    }
                    let claimed_task = self.require_team_task(&task.id)?;
                    let prompt = format!(
                        "Team task {}: {}\n\n{}",
                        task.id,
                        task.title,
                        task.description.as_deref().unwrap_or("")
                    );
                    let agent = match self.spawn_subagent_background_with(
                        session_id,
                        "worker",
                        &prompt,
                        options,
                        |agent_id| {
                            let agent_record = self.store.get_agent(agent_id)?;
                            let event = NewEvent::new(
                                event_session.clone(),
                                KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                                    task_id: task.id.clone(),
                                    status: "in_progress".to_owned(),
                                    action: "dispatch".to_owned(),
                                    agent_id: Some(agent_id.clone()),
                                    agent_session_id: Some(agent_record.child_session_id),
                                    attempt: Some(claimed_task.attempt),
                                    occurred_at: Some(Utc::now().to_rfc3339()),
                                    result_summary: None,
                                }),
                            )
                            .with_turn(turn_id.clone());
                            let event = if event_session == *session_id {
                                event.with_run(run_id.clone())
                            } else {
                                event
                            };
                            #[cfg(test)]
                            {
                                let mut fault = self
                                    .subagent_spawn_fault
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if *fault == crate::coordinator::SubagentSpawnFault::DispatchEvent {
                                    *fault = crate::coordinator::SubagentSpawnFault::None;
                                    return Err(BloraError::Event(
                                        "injected team dispatch event failure".to_owned(),
                                    ));
                                }
                            }
                            let envelope = self
                                .store
                                .record_team_task_dispatch_with_event(&task.id, agent_id, event)?;
                            self.notify(&envelope);
                            Ok(())
                        },
                    ) {
                        Ok(agent) => agent,
                        Err(error) => {
                            let _ = self.store.restore_unclaimed_team_task(&task.id)?;
                            return Err(error);
                        }
                    };
                    dispatched.push(format!("{} -> {agent}", task.id));
                }
                if dispatched.is_empty() {
                    let mut output = vec!["no ready tasks to dispatch".to_owned()];
                    output.extend(skipped);
                    return Ok(output.join("\n"));
                }
                dispatched.extend(skipped);
                Ok(dispatched.join("\n"))
            }
            "delete" => {
                let team = self.require_team(team_id)?;
                for task in self.store.list_team_tasks(&team.id)? {
                    self.store.delete_team_task(&task.id)?;
                }
                self.store.delete_team(&team.id)?;
                Ok(format!("deleted team {}", team.id))
            }
            other => Err(BloraError::Other(format!("unknown team action: {other}"))),
        }
    }

    pub(crate) fn team_task_tool(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
    ) -> Result<String> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("team_task needs action".to_owned()))?;
        let task_id = arguments
            .get("task_id")
            .and_then(Value::as_str)
            .map(TeamTaskId::parse)
            .transpose()?;
        match action {
            "create" => {
                let team_id = arguments
                    .get("team_id")
                    .and_then(Value::as_str)
                    .map(TeamId::parse)
                    .transpose()?
                    .ok_or_else(|| {
                        BloraError::Other("team_task create needs team_id".to_owned())
                    })?;
                let title = arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|title| !title.trim().is_empty())
                    .ok_or_else(|| BloraError::Other("team_task create needs title".to_owned()))?;
                let id = TeamTaskId::generate();
                let now = Utc::now();
                let status = arguments
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("ready");
                if !matches!(status, "backlog" | "ready") {
                    return Err(BloraError::Other(
                        "team_task create status must be backlog or ready".to_owned(),
                    ));
                }
                let status = status.to_owned();
                let column_id = self.column_id_for(&team_id, &status);
                let (_event_session, event) = self.team_task_command_event(
                    &team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    &status,
                    "create",
                    None,
                    None,
                    Some(0),
                )?;
                let envelope = self.store.insert_team_task_with_event(
                    &TeamTaskRecord {
                        dispatch_agent_id: None,
                        attempt: 0,
                        max_attempts: arguments
                            .get("max_attempts")
                            .and_then(Value::as_u64)
                            .map_or(3, |attempts| attempts.clamp(1, 20) as u32),
                        id: id.clone(),
                        team_id,
                        column_id,
                        title: title.to_owned(),
                        description: arguments
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        status: status.clone(),
                        priority: arguments
                            .get("priority")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                        assignee_agent_id: None,
                        depends_on_json: arguments.get("depends_on").map(Value::to_string),
                        blocked_reason: None,
                        review_state: None,
                        heartbeat_at: None,
                        created_at: now,
                        updated_at: now,
                        completed_at: None,
                    },
                    event,
                )?;
                self.notify(&envelope);
                Ok(format!("created team task {id}"))
            }
            "get" => {
                let id = require_task(task_id)?;
                Ok(format_team_task(&self.require_team_task(&id)?))
            }
            "list" => {
                let team_id = arguments
                    .get("team_id")
                    .and_then(Value::as_str)
                    .map(TeamId::parse)
                    .transpose()?
                    .ok_or_else(|| BloraError::Other("team_task list needs team_id".to_owned()))?;
                let tasks = self.store.list_team_tasks(&team_id)?;
                if tasks.is_empty() {
                    return Ok("(no team tasks)".to_owned());
                }
                Ok(tasks
                    .iter()
                    .map(format_team_task)
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "claim" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                self.ensure_dependencies_done(&task)?;
                let assignee = arguments.get("assignee").and_then(Value::as_str);
                let column = self.column_id_for(&task.team_id, "in_progress");
                let next_attempt = task.attempt.saturating_add(1);
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    "in_progress",
                    "claim",
                    None,
                    None,
                    Some(next_attempt),
                )?;
                let Some(envelope) = self.store.claim_team_task_with_event(
                    &id,
                    assignee,
                    column.as_deref(),
                    event,
                )?
                else {
                    return Err(BloraError::IllegalTransition {
                        from: task.status,
                        to: "in_progress (already claimed)".to_owned(),
                    });
                };
                self.notify(&envelope);
                Ok(format!("claimed {id}"))
            }
            "complete" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                let status = match task.status.as_str() {
                    "in_progress" => "review",
                    "review" => "done",
                    _ => {
                        return Err(BloraError::IllegalTransition {
                            from: task.status,
                            to: "done".to_owned(),
                        });
                    }
                };
                let column = self.column_id_for(&task.team_id, status);
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    status,
                    "complete",
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) = self.store.set_team_task_status_with_event(
                    &id,
                    status,
                    column.as_deref(),
                    None,
                    None,
                    (status == "review").then_some("requested"),
                    event,
                )?
                else {
                    return Err(BloraError::IllegalTransition {
                        from: task.status.clone(),
                        to: status.to_owned(),
                    });
                };
                self.notify(&envelope);
                if status == "done" {
                    Ok(format!("completed {id}"))
                } else {
                    Ok(format!("submitted {id} for review"))
                }
            }
            "cancel" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                self.cancel_dispatched_agent(&task)?;
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    "cancelled",
                    "cancel",
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) = self.store.cancel_team_task_with_event(&id, event)? else {
                    return Err(BloraError::IllegalTransition {
                        from: task.status,
                        to: "cancelled".to_owned(),
                    });
                };
                self.notify(&envelope);
                Ok(format!("cancelled {id}"))
            }
            "retry" | "redispatch" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                let column = self.column_id_for(&task.team_id, "ready");
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    "ready",
                    "retry",
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) =
                    self.store
                        .retry_team_task_with_event(&id, column.as_deref(), event)?
                else {
                    return Err(BloraError::IllegalTransition {
                        from: format!("{} after {} attempts", task.status, task.attempt),
                        to: "ready".to_owned(),
                    });
                };
                self.notify(&envelope);
                Ok(format!("re-queued {id}"))
            }
            "block" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                let reason = arguments.get("reason").and_then(Value::as_str);
                let column = self.column_id_for(&task.team_id, "blocked");
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    "blocked",
                    "block",
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) = self.store.set_team_task_status_with_event(
                    &id,
                    "blocked",
                    column.as_deref(),
                    None,
                    reason,
                    None,
                    event,
                )?
                else {
                    return Err(BloraError::IllegalTransition {
                        from: task.status,
                        to: "blocked".to_owned(),
                    });
                };
                self.notify(&envelope);
                Ok(format!("blocked {id}"))
            }
            "unblock" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                let column = self.column_id_for(&task.team_id, "ready");
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    "ready",
                    "unblock",
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) = self.store.set_team_task_status_with_event(
                    &id,
                    "ready",
                    column.as_deref(),
                    None,
                    None,
                    None,
                    event,
                )?
                else {
                    return Err(BloraError::IllegalTransition {
                        from: task.status,
                        to: "ready".to_owned(),
                    });
                };
                self.notify(&envelope);
                Ok(format!("unblocked {id}"))
            }
            "request_review" | "request_changes" | "approve" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                let (status, review) = match action {
                    "request_review" => ("review", "requested"),
                    "request_changes" => ("in_progress", "changes_requested"),
                    _ => ("done", "approved"),
                };
                let column = self.column_id_for(&task.team_id, status);
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    status,
                    action,
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) = self.store.set_team_task_status_with_event(
                    &id,
                    status,
                    column.as_deref(),
                    None,
                    None,
                    Some(review),
                    event,
                )?
                else {
                    return Err(BloraError::IllegalTransition {
                        from: task.status,
                        to: status.to_owned(),
                    });
                };
                self.notify(&envelope);
                Ok(format!("{action} {id}"))
            }
            "update" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                let status = arguments
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| task.status.clone());
                let fallback_column = (status != task.status)
                    .then(|| self.column_id_for(&task.team_id, &status))
                    .flatten();
                let column = arguments
                    .get("column_id")
                    .and_then(Value::as_str)
                    .or(fallback_column.as_deref());
                let assignee = arguments.get("assignee").and_then(Value::as_str);
                let review = arguments.get("review_state").and_then(Value::as_str);
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    &status,
                    "update",
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) = self.store.set_team_task_status_with_event(
                    &id, &status, column, assignee, None, review, event,
                )?
                else {
                    return Err(BloraError::IllegalTransition {
                        from: task.status,
                        to: status,
                    });
                };
                self.notify(&envelope);
                Ok(format!("updated {id}"))
            }
            "heartbeat" => {
                let id = require_task(task_id)?;
                self.store.heartbeat_team_task(&id)?;
                Ok(format!("heartbeat {id}"))
            }
            "comment" => {
                let id = require_task(task_id)?;
                let body = arguments
                    .get("body")
                    .and_then(Value::as_str)
                    .filter(|body| !body.trim().is_empty())
                    .ok_or_else(|| BloraError::Other("team_task comment needs body".to_owned()))?;
                self.store.add_team_comment(&id, "agent", body)?;
                Ok(format!("commented on {id}"))
            }
            "comments" => {
                let id = require_task(task_id)?;
                let comments = self.store.list_team_comments(&id)?;
                if comments.is_empty() {
                    return Ok("(no comments)".to_owned());
                }
                Ok(comments
                    .iter()
                    .map(|(author, body, at)| format!("{author} {}: {body}", at.to_rfc3339()))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "attach" => {
                let id = require_task(task_id)?;
                let path = arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BloraError::Other("team_task attach needs path".to_owned()))?;
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(path);
                let mime = arguments
                    .get("mime")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream");
                let size = arguments.get("size").and_then(Value::as_i64).unwrap_or(0);
                self.store
                    .add_team_attachment(&id, name, mime, size, "", path)?;
                Ok(format!("attached {path} to {id}"))
            }
            "attachments" => {
                let id = require_task(task_id)?;
                let attachments = self.store.list_team_attachments(&id)?;
                if attachments.is_empty() {
                    return Ok("(no attachments)".to_owned());
                }
                Ok(attachments
                    .iter()
                    .map(|attachment| {
                        format!(
                            "{}  {}  {}  {}",
                            attachment.name, attachment.mime, attachment.size, attachment.path
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "link" => {
                let id = require_task(task_id)?;
                let kind = arguments
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("url");
                let target = arguments
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BloraError::Other("team_task link needs target".to_owned()))?;
                self.store.add_team_link(&id, kind, target)?;
                Ok(format!("linked {target} to {id}"))
            }
            "links" => {
                let id = require_task(task_id)?;
                let links = self.store.list_team_links(&id)?;
                if links.is_empty() {
                    return Ok("(no links)".to_owned());
                }
                Ok(links
                    .iter()
                    .map(|link| format!("{}  {}", link.kind, link.target))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "delete" => {
                let id = require_task(task_id)?;
                let task = self.require_team_task(&id)?;
                let (_event_session, event) = self.team_task_command_event(
                    &task.team_id,
                    session_id,
                    run_id,
                    turn_id,
                    &id,
                    "deleted",
                    "delete",
                    None,
                    None,
                    Some(task.attempt),
                )?;
                let Some(envelope) = self.store.delete_team_task_with_event(&id, event)? else {
                    return Err(BloraError::Other("team task not found".to_owned()));
                };
                self.notify(&envelope);
                Ok(format!("deleted {id}"))
            }
            other => Err(BloraError::Other(format!(
                "unknown team_task action: {other}"
            ))),
        }
    }

    fn require_team(&self, id: Option<TeamId>) -> Result<TeamRecord> {
        let id = id.ok_or_else(|| BloraError::Other("team action needs team_id".to_owned()))?;
        self.store
            .get_team(&id)?
            .ok_or_else(|| BloraError::Other("team not found".to_owned()))
    }

    fn require_team_task(&self, id: &TeamTaskId) -> Result<TeamTaskRecord> {
        self.store
            .get_team_task(id)?
            .ok_or_else(|| BloraError::Other("team task not found".to_owned()))
    }

    fn column_id_for(&self, team_id: &TeamId, status: &str) -> Option<String> {
        self.store
            .list_team_columns(team_id)
            .ok()?
            .into_iter()
            .find(|column| status_matches_column(status, &column.name))
            .map(|column| column.id)
    }

    fn ensure_dependencies_done(&self, task: &TeamTaskRecord) -> Result<()> {
        let Some(dependencies) = &task.depends_on_json else {
            return Ok(());
        };
        let ids: Vec<String> = serde_json::from_str(dependencies).map_err(|_| {
            BloraError::Other("team task dependencies must be a JSON string array".to_owned())
        })?;
        for id in ids {
            let dependency = TeamTaskId::parse(&id)?;
            let Some(dependency) = self.store.get_team_task(&dependency)? else {
                return Err(BloraError::Other(format!(
                    "task {} depends on missing task {dependency}",
                    task.id
                )));
            };
            if dependency.status != "done" {
                return Err(BloraError::Other(format!(
                    "task {} depends on {} which is {}",
                    task.id, dependency.id, dependency.status
                )));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn team_task_command_event(
        &self,
        team_id: &TeamId,
        caller_session: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        task_id: &TeamTaskId,
        status: &str,
        action: &str,
        agent_id: Option<AgentId>,
        agent_session_id: Option<SessionId>,
        attempt: Option<u32>,
    ) -> Result<(SessionId, NewEvent)> {
        let event_session = self
            .team_event_session(team_id)?
            .unwrap_or_else(|| caller_session.clone());
        let event = team_task_event(
            event_session.clone(),
            task_id,
            status,
            action,
            agent_id,
            agent_session_id,
            attempt,
            None,
        )
        .with_turn(turn_id.clone());
        let event = if event_session == *caller_session {
            event.with_run(run_id.clone())
        } else {
            event
        };
        Ok((event_session, event))
    }
}

fn team_task_event(
    session_id: SessionId,
    task_id: &TeamTaskId,
    status: &str,
    action: &str,
    agent_id: Option<AgentId>,
    agent_session_id: Option<SessionId>,
    attempt: Option<u32>,
    result_summary: Option<String>,
) -> NewEvent {
    NewEvent::new(
        session_id,
        KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
            task_id: task_id.clone(),
            status: status.to_owned(),
            action: action.to_owned(),
            agent_id,
            agent_session_id,
            attempt,
            occurred_at: Some(Utc::now().to_rfc3339()),
            result_summary,
        }),
    )
}

fn require_task(id: Option<TeamTaskId>) -> Result<TeamTaskId> {
    id.ok_or_else(|| BloraError::Other("team_task action needs task_id".to_owned()))
}

fn status_matches_column(status: &str, name: &str) -> bool {
    name.to_ascii_lowercase().replace(' ', "_") == status
}

fn format_team_task(task: &TeamTaskRecord) -> String {
    json!({
        "id": task.id,
        "team_id": task.team_id,
        "column_id": task.column_id,
        "title": task.title,
        "status": task.status,
        "priority": task.priority,
        "assignee": task.assignee_agent_id,
        "dispatch_agent_id": task.dispatch_agent_id,
        "description": task.description,
        "depends_on": task
            .depends_on_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or_else(|| task.depends_on_json.as_ref().map_or(Value::Null, |raw| Value::String(raw.clone()))),
        "attempt": task.attempt,
        "max_attempts": task.max_attempts,
        "blocked_reason": task.blocked_reason,
        "review_state": task.review_state,
        "heartbeat_at": task.heartbeat_at,
        "created_at": task.created_at,
        "updated_at": task.updated_at,
        "completed_at": task.completed_at,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_storage::{CreateSession, SqliteStore};

    #[test]
    fn move_team_task_updates_column_and_status() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let owner_session = runtime
            .store
            .create_session(CreateSession {
                title: None,
                workspace_path: env!("CARGO_MANIFEST_DIR").to_owned(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let team_id = TeamId::generate();
        let now = Utc::now();
        runtime
            .store
            .insert_team(&TeamRecord {
                owner_session_id: Some(owner_session.clone()),
                id: team_id.clone(),
                workspace_path: env!("CARGO_MANIFEST_DIR").to_owned(),
                name: "Board".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        runtime
            .store
            .insert_team_column(&TeamColumnRecord {
                id: "col_ready".to_owned(),
                team_id: team_id.clone(),
                name: "Ready".to_owned(),
                position: 0,
                wip_limit: None,
            })
            .unwrap();
        runtime
            .store
            .insert_team_column(&TeamColumnRecord {
                id: "col_progress".to_owned(),
                team_id: team_id.clone(),
                name: "In Progress".to_owned(),
                position: 1,
                wip_limit: None,
            })
            .unwrap();
        let task_id = TeamTaskId::generate();
        runtime
            .store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
                id: task_id.clone(),
                team_id: team_id.clone(),
                column_id: None,
                title: "Ship it".to_owned(),
                description: None,
                status: "backlog".to_owned(),
                priority: 1,
                assignee_agent_id: None,
                depends_on_json: None,
                blocked_reason: None,
                review_state: None,
                heartbeat_at: None,
                created_at: now,
                updated_at: now,
                completed_at: None,
            })
            .unwrap();
        runtime
            .move_team_task(&team_id, &task_id, "col_ready")
            .unwrap();
        let moved = runtime
            .move_team_task(&team_id, &task_id, "col_progress")
            .unwrap();
        assert_eq!(moved.column_id.as_deref(), Some("col_progress"));
        assert_eq!(moved.status, "in_progress");
        let events = runtime.store.load_events(&owner_session).unwrap();
        assert_eq!(events.last().unwrap().event_type, "team.task.updated");
        assert_eq!(events.last().unwrap().payload["action"], "move");
        assert_eq!(events.last().unwrap().payload["status"], "in_progress");
    }

    #[test]
    fn move_team_task_rejects_foreign_team() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let team_id = TeamId::generate();
        let other = TeamId::generate();
        let now = Utc::now();
        runtime
            .store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: other.clone(),
                workspace_path: env!("CARGO_MANIFEST_DIR").to_owned(),
                name: "Other".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task_id = TeamTaskId::generate();
        runtime
            .store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
                id: task_id.clone(),
                team_id: other,
                column_id: None,
                title: "Foreign".to_owned(),
                description: None,
                status: "backlog".to_owned(),
                priority: 0,
                assignee_agent_id: None,
                depends_on_json: None,
                blocked_reason: None,
                review_state: None,
                heartbeat_at: None,
                created_at: now,
                updated_at: now,
                completed_at: None,
            })
            .unwrap();
        assert!(
            runtime
                .move_team_task(&team_id, &task_id, "col_progress")
                .is_err()
        );
    }

    #[test]
    fn team_task_create_rejects_non_initial_statuses() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = runtime
            .store
            .create_session(CreateSession {
                title: None,
                workspace_path: env!("CARGO_MANIFEST_DIR").to_owned(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let turn_id = TurnId::generate();
        crate::test_support::run_text(&runtime, &session, "init guard team", &["done"]).unwrap();
        let run_id = runtime
            .show_session(&session)
            .unwrap()
            .runs
            .last()
            .unwrap()
            .id
            .clone();
        runtime
            .team_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"create","name":"guard"}),
                &RunOptions::default(),
            )
            .unwrap();
        let team = runtime
            .store
            .list_teams(env!("CARGO_MANIFEST_DIR"))
            .unwrap()[0]
            .id
            .clone();
        for status in [
            "in_progress",
            "review",
            "blocked",
            "done",
            "failed",
            "cancelled",
            "interrupted",
        ] {
            let error = runtime
                .team_task_tool(
                    &session,
                    &run_id,
                    &turn_id,
                    &json!({"action":"create","team_id":team,"title":"bad","status":status}),
                )
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("team_task create status must be backlog or ready"),
                "{status}"
            );
        }
        assert!(runtime.store.list_team_tasks(&team).unwrap().is_empty());
        for status in ["backlog", "ready"] {
            runtime
                .team_task_tool(
                    &session,
                    &run_id,
                    &turn_id,
                    &json!({"action":"create","team_id":team,"title":"ok","status":status}),
                )
                .unwrap();
        }
        assert_eq!(runtime.store.list_team_tasks(&team).unwrap().len(), 2);
    }
}
