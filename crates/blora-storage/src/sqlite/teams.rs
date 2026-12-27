use super::*;

impl SqliteStore {
    pub(crate) fn validate_team_task_transition(from: &str, to: &str) -> Result<()> {
        if !matches!(
            from,
            "backlog"
                | "ready"
                | "in_progress"
                | "review"
                | "blocked"
                | "done"
                | "failed"
                | "cancelled"
                | "interrupted"
        ) {
            return Err(BloraError::storage(format!(
                "invalid stored team task status: {from}"
            )));
        }
        if !matches!(
            to,
            "backlog"
                | "ready"
                | "in_progress"
                | "review"
                | "blocked"
                | "done"
                | "failed"
                | "cancelled"
                | "interrupted"
        ) {
            return Err(BloraError::storage("invalid team task status"));
        }
        let valid = match (from, to) {
            (from, to) if from == to => true,
            ("backlog", "ready" | "blocked" | "cancelled" | "failed") => true,
            ("ready", "in_progress" | "backlog" | "blocked" | "cancelled" | "failed") => true,
            ("in_progress", "review" | "blocked" | "failed" | "cancelled" | "interrupted") => true,
            ("in_progress", "ready") => true,
            ("review", "in_progress" | "done" | "failed" | "cancelled" | "interrupted") => true,
            ("blocked", "ready" | "backlog" | "in_progress" | "cancelled" | "failed") => true,
            ("interrupted", "ready" | "blocked" | "cancelled") => true,
            ("failed", "ready" | "cancelled") => true,
            ("cancelled", "ready") => true,
            _ => false,
        };
        if !valid {
            return Err(BloraError::IllegalTransition {
                from: from.to_owned(),
                to: to.to_owned(),
            });
        }
        Ok(())
    }

    fn validate_team_task_dependencies(
        tx: &rusqlite::Transaction<'_>,
        id: &blora_types::TeamTaskId,
        depends_on_json: Option<&str>,
    ) -> Result<()> {
        let Some(depends_on_json) = depends_on_json else {
            return Ok(());
        };
        let dependencies: Vec<String> = serde_json::from_str(depends_on_json).map_err(|_| {
            BloraError::storage("team task dependencies must be a JSON string array")
        })?;
        for dependency in dependencies {
            let dependency_id = blora_types::TeamTaskId::parse(&dependency)?;
            let status: Option<String> = tx
                .query_row(
                    "SELECT status FROM team_tasks WHERE id=?1",
                    [dependency_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(BloraError::storage)?;
            match status.as_deref() {
                Some("done") => {}
                Some(status) => {
                    return Err(BloraError::Other(format!(
                        "task {id} depends on {dependency_id} which is {status}"
                    )));
                }
                None => {
                    return Err(BloraError::Other(format!(
                        "task {id} depends on missing task {dependency_id}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn get_team_task_for_agent(&self, agent: &AgentId) -> Result<Option<TeamTaskRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, team_id, column_id, title, description, status, priority,
                    assignee_agent_id, depends_on_json, blocked_reason, review_state,
                    heartbeat_at, created_at, updated_at, completed_at,
                    dispatch_agent_id, attempt, max_attempts
             FROM team_tasks
             WHERE dispatch_agent_id=?1
                OR (assignee_agent_id=?1 AND dispatch_agent_id IS NULL)
             ORDER BY CASE WHEN dispatch_agent_id=?1 THEN 0 ELSE 1 END,
                      updated_at DESC
             LIMIT 1",
            [agent.as_str()],
            team_records::team_task_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(team_records::row_to_team_task)
        .transpose()
    }

    pub fn claim_team_task(
        &self,
        id: &blora_types::TeamTaskId,
        assignee: Option<&str>,
        column_id: Option<&str>,
    ) -> Result<bool> {
        let (claimed, _) = self.claim_team_task_inner(id, assignee, column_id, None)?;
        Ok(claimed)
    }

    pub fn claim_team_task_with_event(
        &self,
        id: &blora_types::TeamTaskId,
        assignee: Option<&str>,
        column_id: Option<&str>,
        event: NewEvent,
    ) -> Result<Option<EventEnvelope>> {
        let (claimed, envelope) =
            self.claim_team_task_inner(id, assignee, column_id, Some(event))?;
        Ok(claimed.then_some(envelope).flatten())
    }

    fn claim_team_task_inner(
        &self,
        id: &blora_types::TeamTaskId,
        assignee: Option<&str>,
        column_id: Option<&str>,
        event: Option<NewEvent>,
    ) -> Result<(bool, Option<EventEnvelope>)> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let task: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT status, depends_on_json FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some((status, depends_on_json)) = task else {
            return Ok((false, None));
        };
        if status != "ready" {
            return Ok((false, None));
        }
        Self::validate_team_task_dependencies(&tx, id, depends_on_json.as_deref())?;
        let now = Utc::now().to_rfc3339();
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status='in_progress',
                    attempt=attempt+1,
                    column_id=COALESCE(?2,column_id),
                    assignee_agent_id=COALESCE(?3,assignee_agent_id),
                    completed_at=NULL, updated_at=?4, dispatch_agent_id=NULL
                 WHERE id=?1 AND status='ready' AND dispatch_agent_id IS NULL
                   AND attempt < max_attempts",
                params![id.as_str(), column_id, assignee, now],
            )
            .map_err(BloraError::storage)?;
        if changed != 1 {
            tx.commit().map_err(BloraError::storage)?;
            return Ok((false, None));
        }
        let envelope = event
            .map(|event| self.append_in_transaction(&tx, event))
            .transpose()?;
        tx.commit().map_err(BloraError::storage)?;
        Ok((true, envelope))
    }

    pub fn restore_unclaimed_team_task(&self, id: &blora_types::TeamTaskId) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let current_status: Option<String> = tx
            .query_row(
                "SELECT status FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(current_status) = current_status else {
            return Ok(false);
        };
        if current_status != "in_progress" {
            return Ok(false);
        }
        Self::validate_team_task_transition(&current_status, "ready")?;
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status='ready',
                    column_id=COALESCE((SELECT id FROM team_columns
                        WHERE team_id=team_tasks.team_id
                          AND lower(replace(name, ' ', '_'))='ready'
                        ORDER BY position ASC LIMIT 1), column_id),
                    attempt=CASE WHEN attempt > 0 THEN attempt - 1 ELSE 0 END,
                    completed_at=NULL, dispatch_agent_id=NULL, updated_at=?2
                 WHERE id=?1 AND status='in_progress' AND dispatch_agent_id IS NULL",
                params![id.as_str(), Utc::now().to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(changed == 1)
    }

    pub fn insert_team(&self, team: &TeamRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO teams (id, owner_session_id, workspace_path, name, description, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                team.id.as_str(),
                team.owner_session_id.as_ref().map(SessionId::as_str),
                team.workspace_path,
                team.name,
                team.description,
                team.created_at.to_rfc3339(),
                team.updated_at.to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_teams(&self, workspace_path: &str) -> Result<Vec<TeamRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, owner_session_id, workspace_path, name, description, created_at, updated_at
                 FROM teams WHERE workspace_path = ?1 ORDER BY name ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![workspace_path], team_records::team_row)
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(team_records::row_to_team(
                row.map_err(BloraError::storage)?,
            )?);
        }
        Ok(out)
    }

    pub fn get_team(&self, id: &blora_types::TeamId) -> Result<Option<TeamRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, owner_session_id, workspace_path, name, description, created_at, updated_at
             FROM teams WHERE id = ?1",
            params![id.as_str()],
            team_records::team_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(team_records::row_to_team)
        .transpose()
    }

    pub fn delete_team(&self, id: &blora_types::TeamId) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute("DELETE FROM teams WHERE id = ?1", params![id.as_str()])
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn insert_team_task(&self, task: &TeamTaskRecord) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        self.insert_team_task_in_transaction(&tx, task)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn insert_team_task_with_event(
        &self,
        task: &TeamTaskRecord,
        event: NewEvent,
    ) -> Result<EventEnvelope> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        self.insert_team_task_in_transaction(&tx, task)?;
        let envelope = self.append_in_transaction(&tx, event)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(envelope)
    }

    fn insert_team_task_in_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
        task: &TeamTaskRecord,
    ) -> Result<()> {
        Self::validate_team_task_transition(&task.status, &task.status)?;
        tx.execute(
            "INSERT INTO team_tasks
             (id, team_id, column_id, title, description, status, priority, assignee_agent_id,
              depends_on_json, blocked_reason, review_state, heartbeat_at, created_at, updated_at, completed_at, dispatch_agent_id, attempt, max_attempts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                task.id.as_str(),
                task.team_id.as_str(),
                task.column_id,
                task.title,
                task.description,
                task.status,
                task.priority,
                task.assignee_agent_id.as_ref().map(AgentId::as_str),
                task.depends_on_json,
                task.blocked_reason,
                task.review_state,
                task.heartbeat_at.map(|time| time.to_rfc3339()),
                task.created_at.to_rfc3339(),
                task.updated_at.to_rfc3339(),
                task.completed_at.map(|time| time.to_rfc3339()),
                task.dispatch_agent_id.as_ref().map(AgentId::as_str),
                task.attempt,
                task.max_attempts
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn record_team_task_dispatch(
        &self,
        id: &blora_types::TeamTaskId,
        agent: &AgentId,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        self.record_team_task_dispatch_in_transaction(&tx, id, agent)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn record_team_task_dispatch_with_event(
        &self,
        id: &blora_types::TeamTaskId,
        agent: &AgentId,
        event: NewEvent,
    ) -> Result<EventEnvelope> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        self.record_team_task_dispatch_in_transaction(&tx, id, agent)?;
        let envelope = self.append_in_transaction(&tx, event)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(envelope)
    }

    fn record_team_task_dispatch_in_transaction(
        &self,
        tx: &rusqlite::Transaction<'_>,
        id: &blora_types::TeamTaskId,
        agent: &AgentId,
    ) -> Result<()> {
        let team: Option<String> = tx
            .query_row(
                "SELECT team_id FROM team_tasks WHERE id=?1 AND status='in_progress' AND dispatch_agent_id IS NULL",
                [id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(team) = team else {
            return Err(BloraError::IllegalTransition {
                from: "task dispatch reservation changed".to_owned(),
                to: "agent dispatched".to_owned(),
            });
        };
        let workspace: String = tx
            .query_row(
                "SELECT workspace_path FROM teams WHERE id=?1",
                [&team],
                |row| row.get(0),
            )
            .map_err(BloraError::storage)?;
        let agent_workspace: Option<String> = tx
            .query_row(
                "SELECT sessions.workspace_path FROM agents JOIN sessions ON sessions.id=agents.parent_session_id WHERE agents.id=?1",
                [agent.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        if agent_workspace.as_deref().is_none_or(|agent_workspace| {
            canonical_workspace_path(agent_workspace) != canonical_workspace_path(&workspace)
        }) {
            return Err(BloraError::storage(
                "dispatched agent is not in the team's workspace",
            ));
        }
        let changed = tx
            .execute(
                "UPDATE team_tasks SET dispatch_agent_id=?2,
                    assignee_agent_id=COALESCE(assignee_agent_id, ?2), updated_at=?3
                 WHERE id=?1 AND status='in_progress' AND dispatch_agent_id IS NULL",
                params![id.as_str(), agent.as_str(), Utc::now().to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
        if changed != 1 {
            return Err(BloraError::IllegalTransition {
                from: "task dispatch reservation changed".to_owned(),
                to: "agent dispatched".to_owned(),
            });
        }
        Ok(())
    }

    pub fn finish_team_task_dispatch_with_event(
        &self,
        agent: &AgentId,
        status: &str,
        event: NewEvent,
    ) -> Result<Option<EventEnvelope>> {
        if !matches!(status, "review" | "failed" | "cancelled" | "interrupted") {
            return Err(BloraError::storage("invalid team dispatch terminal status"));
        }
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let task_id: Option<String> = tx
            .query_row(
                "SELECT id FROM team_tasks WHERE dispatch_agent_id=?1 AND status IN ('in_progress','review')",
                [agent.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(task_id) = task_id else {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        };
        let current_status: String = tx
            .query_row(
                "SELECT status FROM team_tasks WHERE id=?1",
                [&task_id],
                |row| row.get(0),
            )
            .map_err(BloraError::storage)?;
        Self::validate_team_task_transition(&current_status, status)?;
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status=?2, updated_at=?3,
                    completed_at=CASE WHEN ?2 IN ('done','cancelled') THEN ?3 ELSE NULL END,
                    blocked_reason=CASE WHEN ?2='interrupted' THEN 'worker interrupted' ELSE blocked_reason END,
                    dispatch_agent_id=CASE WHEN ?2='review' THEN dispatch_agent_id ELSE NULL END
                 WHERE id=?1 AND status=?4 AND dispatch_agent_id=?5",
                params![task_id, status, Utc::now().to_rfc3339(), current_status, agent.as_str()],
            )
            .map_err(BloraError::storage)?;
        if changed != 1 {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        let envelope = self.append_in_transaction(&tx, event)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(Some(envelope))
    }

    pub fn team_agent_ids(&self, workspace: &str) -> Result<Vec<(blora_types::TeamId, AgentId)>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
            "SELECT DISTINCT team_tasks.team_id, team_tasks.dispatch_agent_id, sessions.workspace_path
             FROM team_tasks JOIN teams ON teams.id=team_tasks.team_id
             JOIN agents ON agents.id=team_tasks.dispatch_agent_id
             JOIN sessions ON sessions.id=agents.parent_session_id
             WHERE sessions.workspace_path=teams.workspace_path
               AND team_tasks.dispatch_agent_id IS NOT NULL AND team_tasks.status IN ('in_progress','review')",
            )
            .map_err(BloraError::storage)?;
        // Match by canonical path in Rust below rather than exact string equality
        // in SQL: callers pass canonicalized paths while rows may store symlinked
        // (macOS /var) or non-verbatim (Windows) path spellings.
        let rows = stmt
            .query_map(rusqlite::params![], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(BloraError::storage)?;
        rows.map(|row| {
            let (team, agent, agent_workspace) = row.map_err(BloraError::storage)?;
            if canonical_workspace_path(&agent_workspace) != canonical_workspace_path(workspace) {
                return Ok(None);
            }
            Ok(Some((
                blora_types::TeamId::parse(&team)?,
                AgentId::parse(&agent)?,
            )))
        })
        .filter_map(|row| row.transpose())
        .collect()
    }

    pub fn agent_is_active_in_team(
        &self,
        team: &blora_types::TeamId,
        agent: &AgentId,
    ) -> Result<bool> {
        let conn = self.lock();
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM team_tasks
                WHERE team_id=?1 AND dispatch_agent_id=?2 AND status IN ('in_progress','review')
             )",
            params![team.as_str(), agent.as_str()],
            |row| row.get(0),
        )
        .map_err(BloraError::storage)
    }

    pub fn list_team_tasks(&self, team_id: &blora_types::TeamId) -> Result<Vec<TeamTaskRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, team_id, column_id, title, description, status, priority, assignee_agent_id,
                        depends_on_json, blocked_reason, review_state, heartbeat_at, created_at,
                        updated_at, completed_at, dispatch_agent_id, attempt, max_attempts
                 FROM team_tasks WHERE team_id = ?1 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![team_id.as_str()], team_records::team_task_row)
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(team_records::row_to_team_task(
                row.map_err(BloraError::storage)?,
            )?);
        }
        Ok(out)
    }

    pub fn get_team_task(&self, id: &blora_types::TeamTaskId) -> Result<Option<TeamTaskRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, team_id, column_id, title, description, status, priority, assignee_agent_id,
                    depends_on_json, blocked_reason, review_state, heartbeat_at, created_at,
                    updated_at, completed_at, dispatch_agent_id, attempt, max_attempts
             FROM team_tasks WHERE id = ?1",
            params![id.as_str()],
            team_records::team_task_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(team_records::row_to_team_task)
        .transpose()
    }

    pub fn set_team_task_status(
        &self,
        id: &blora_types::TeamTaskId,
        status: &str,
        column_id: Option<&str>,
        assignee: Option<&str>,
        blocked_reason: Option<&str>,
        review_state: Option<&str>,
    ) -> Result<bool> {
        if !matches!(
            status,
            "backlog"
                | "ready"
                | "in_progress"
                | "review"
                | "blocked"
                | "done"
                | "failed"
                | "cancelled"
                | "interrupted"
        ) {
            return Err(BloraError::storage("invalid team task status"));
        }
        let mut conn = self.lock();
        let now = Utc::now().to_rfc3339();
        let completed_at = matches!(status, "done" | "cancelled").then(|| now.clone());
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let current_status: Option<String> = tx
            .query_row(
                "SELECT status FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(current_status) = current_status else {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(false);
        };
        Self::validate_team_task_transition(&current_status, status)?;
        if status == "in_progress" {
            let depends_on_json: Option<String> = tx
                .query_row(
                    "SELECT depends_on_json FROM team_tasks WHERE id=?1",
                    [id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(BloraError::storage)?
                .flatten();
            Self::validate_team_task_dependencies(&tx, id, depends_on_json.as_deref())?;
        }
        let changed = tx
            .execute(
                "UPDATE team_tasks SET
                    status = ?2,
                    column_id = COALESCE(?3, column_id),
                    assignee_agent_id = COALESCE(?4, assignee_agent_id),
                    blocked_reason = ?5,
                    review_state = COALESCE(?6, review_state),
                    completed_at = ?7,
                    updated_at = ?8,
                    dispatch_agent_id = CASE WHEN ?2 IN ('in_progress', 'review') THEN dispatch_agent_id ELSE NULL END
                 WHERE id = ?1 AND status = ?9",
                params![
                    id.as_str(),
                    status,
                    column_id,
                    assignee,
                    blocked_reason,
                    review_state,
                    completed_at,
                    now,
                    current_status
                ],
            )
            .map_err(BloraError::storage)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn set_team_task_status_with_event(
        &self,
        id: &blora_types::TeamTaskId,
        status: &str,
        column_id: Option<&str>,
        assignee: Option<&str>,
        blocked_reason: Option<&str>,
        review_state: Option<&str>,
        event: NewEvent,
    ) -> Result<Option<EventEnvelope>> {
        if !matches!(
            status,
            "backlog"
                | "ready"
                | "in_progress"
                | "review"
                | "blocked"
                | "done"
                | "failed"
                | "cancelled"
                | "interrupted"
        ) {
            return Err(BloraError::storage("invalid team task status"));
        }
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let current_status: Option<String> = tx
            .query_row(
                "SELECT status FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(current_status) = current_status else {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        };
        Self::validate_team_task_transition(&current_status, status)?;
        if status == "in_progress" {
            let depends_on_json: Option<String> = tx
                .query_row(
                    "SELECT depends_on_json FROM team_tasks WHERE id=?1",
                    [id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(BloraError::storage)?
                .flatten();
            Self::validate_team_task_dependencies(&tx, id, depends_on_json.as_deref())?;
        }
        let now = Utc::now().to_rfc3339();
        let completed_at = matches!(status, "done" | "cancelled").then(|| now.clone());
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status=?2, column_id=COALESCE(?3,column_id),
                    assignee_agent_id=COALESCE(?4,assignee_agent_id), blocked_reason=?5,
                    review_state=COALESCE(?6,review_state), completed_at=?7, updated_at=?8,
                    dispatch_agent_id=CASE WHEN ?2 IN ('in_progress','review') THEN dispatch_agent_id ELSE NULL END
                 WHERE id=?1 AND status=?9",
                params![id.as_str(), status, column_id, assignee, blocked_reason, review_state, completed_at, now, current_status],
            )
            .map_err(BloraError::storage)?;
        if changed == 0 {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        let envelope = self.append_in_transaction(&tx, event)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(Some(envelope))
    }

    pub fn retry_team_task(
        &self,
        id: &blora_types::TeamTaskId,
        column_id: Option<&str>,
    ) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let current: Option<(String, u32, u32)> = tx
            .query_row(
                "SELECT status, attempt, max_attempts FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some((current_status, attempt, max_attempts)) = current else {
            return Ok(false);
        };
        if !matches!(
            current_status.as_str(),
            "failed" | "interrupted" | "cancelled"
        ) {
            return Ok(false);
        }
        Self::validate_team_task_transition(&current_status, "ready")?;
        if attempt >= max_attempts {
            return Ok(false);
        }
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status='ready', column_id=COALESCE(?2,column_id),
                    blocked_reason=NULL, completed_at=NULL, dispatch_agent_id=NULL, updated_at=?3
                 WHERE id=?1 AND status=?4 AND attempt < max_attempts",
                params![
                    id.as_str(),
                    column_id,
                    Utc::now().to_rfc3339(),
                    current_status
                ],
            )
            .map_err(BloraError::storage)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(changed == 1)
    }

    pub fn retry_team_task_with_event(
        &self,
        id: &blora_types::TeamTaskId,
        column_id: Option<&str>,
        event: NewEvent,
    ) -> Result<Option<EventEnvelope>> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let current: Option<(String, u32, u32)> = tx
            .query_row(
                "SELECT status, attempt, max_attempts FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some((current_status, attempt, max_attempts)) = current else {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        };
        if !matches!(
            current_status.as_str(),
            "failed" | "interrupted" | "cancelled"
        ) {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        Self::validate_team_task_transition(&current_status, "ready")?;
        if attempt >= max_attempts {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status='ready', column_id=COALESCE(?2,column_id),
                    blocked_reason=NULL, completed_at=NULL, dispatch_agent_id=NULL, updated_at=?3
                 WHERE id=?1 AND status=?4 AND attempt < max_attempts",
                params![
                    id.as_str(),
                    column_id,
                    Utc::now().to_rfc3339(),
                    current_status
                ],
            )
            .map_err(BloraError::storage)?;
        if changed != 1 {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        let envelope = self.append_in_transaction(&tx, event)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(Some(envelope))
    }

    pub fn cancel_team_task(&self, id: &blora_types::TeamTaskId) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let current_status: Option<String> = tx
            .query_row(
                "SELECT status FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(current_status) = current_status else {
            return Ok(false);
        };
        if matches!(current_status.as_str(), "done" | "cancelled") {
            return Ok(false);
        }
        Self::validate_team_task_transition(&current_status, "cancelled")?;
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status='cancelled', completed_at=?2, dispatch_agent_id=NULL,
                    updated_at=?2 WHERE id=?1 AND status=?3",
                params![id.as_str(), Utc::now().to_rfc3339(), current_status],
            )
            .map_err(BloraError::storage)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(changed == 1)
    }

    pub fn cancel_team_task_with_event(
        &self,
        id: &blora_types::TeamTaskId,
        event: NewEvent,
    ) -> Result<Option<EventEnvelope>> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let current_status: Option<String> = tx
            .query_row(
                "SELECT status FROM team_tasks WHERE id=?1",
                [id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(current_status) = current_status else {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        };
        if matches!(current_status.as_str(), "done" | "cancelled") {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        Self::validate_team_task_transition(&current_status, "cancelled")?;
        let changed = tx
            .execute(
                "UPDATE team_tasks SET status='cancelled', completed_at=?2, dispatch_agent_id=NULL, updated_at=?2
                 WHERE id=?1 AND status=?3",
                params![id.as_str(), Utc::now().to_rfc3339(), current_status],
            )
            .map_err(BloraError::storage)?;
        if changed != 1 {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        let envelope = self.append_in_transaction(&tx, event)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(Some(envelope))
    }

    #[allow(clippy::type_complexity)]
    pub fn reconcile_stale_team_dispatches(
        &self,
        stale_before: chrono::DateTime<Utc>,
    ) -> Result<Vec<(blora_types::TeamTaskId, AgentId, SessionId, SessionId, u32)>> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let mut statement = tx
            .prepare(
                "SELECT team_tasks.id, team_tasks.dispatch_agent_id,
                        COALESCE(teams.owner_session_id, agents.parent_session_id),
                        agents.parent_session_id, agents.child_session_id, team_tasks.attempt
                 FROM team_tasks
                 JOIN teams ON teams.id = team_tasks.team_id
                 JOIN agents ON agents.id = team_tasks.dispatch_agent_id
                 WHERE team_tasks.status IN ('in_progress', 'review')
                   AND team_tasks.dispatch_agent_id IS NOT NULL
                   AND team_tasks.updated_at < ?1",
            )
            .map_err(BloraError::storage)?;
        let rows = statement
            .query_map([stale_before.to_rfc3339()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, u32>(5)?,
                ))
            })
            .map_err(BloraError::storage)?;
        let records = rows
            .map(|row| {
                let (task, agent, event_session, parent, child, attempt) =
                    row.map_err(BloraError::storage)?;
                Ok((
                    blora_types::TeamTaskId::parse(task)?,
                    AgentId::parse(agent)?,
                    SessionId::parse(event_session)?,
                    SessionId::parse(parent)?,
                    SessionId::parse(child)?,
                    attempt,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        drop(statement);
        let now = Utc::now();
        let mut recovered = Vec::with_capacity(records.len());
        for (task, agent, event_session, parent_session, child_session, attempt) in &records {
            let event = NewEvent::new(
                event_session.clone(),
                KnownPayload::TeamTaskUpdated(blora_events::TeamTaskUpdated {
                    task_id: task.clone(),
                    status: "interrupted".to_owned(),
                    action: "stale_dispatch_recovered".to_owned(),
                    agent_id: Some(agent.clone()),
                    agent_session_id: Some(child_session.clone()),
                    attempt: Some(*attempt),
                    occurred_at: Some(now.to_rfc3339()),
                    result_summary: None,
                }),
            );
            tx.execute(
                "UPDATE team_tasks SET status='interrupted', dispatch_agent_id=NULL,
                    blocked_reason='dispatch became stale', completed_at=NULL, updated_at=?2
                 WHERE id=?1 AND status IN ('in_progress','review')",
                params![task.as_str(), now.to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
            self.append_in_transaction(&tx, event)?;
            recovered.push((
                task.clone(),
                agent.clone(),
                parent_session.clone(),
                child_session.clone(),
                *attempt,
            ));
        }
        tx.commit().map_err(BloraError::storage)?;
        Ok(recovered)
    }

    pub fn heartbeat_team_task(&self, id: &blora_types::TeamTaskId) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE team_tasks SET heartbeat_at = ?2, updated_at = ?2 WHERE id = ?1",
                params![id.as_str(), Utc::now().to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn delete_team_task(&self, id: &blora_types::TeamTaskId) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute("DELETE FROM team_tasks WHERE id = ?1", params![id.as_str()])
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn delete_team_task_with_event(
        &self,
        id: &blora_types::TeamTaskId,
        event: NewEvent,
    ) -> Result<Option<EventEnvelope>> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let changed = tx
            .execute("DELETE FROM team_tasks WHERE id = ?1", params![id.as_str()])
            .map_err(BloraError::storage)?;
        if changed != 1 {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(None);
        }
        let envelope = self.append_in_transaction(&tx, event)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(Some(envelope))
    }

    pub fn add_team_comment(
        &self,
        task_id: &blora_types::TeamTaskId,
        author: &str,
        body: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO team_task_comments (id, task_id, author, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                format!(
                    "cmt_{}",
                    Utc::now().timestamp_nanos_opt().unwrap_or_default()
                ),
                task_id.as_str(),
                author,
                body,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn insert_team_column(&self, column: &TeamColumnRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO team_columns (id, team_id, name, position, wip_limit, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                column.id,
                column.team_id.as_str(),
                column.name,
                column.position,
                column.wip_limit,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_team_columns(
        &self,
        team_id: &blora_types::TeamId,
    ) -> Result<Vec<TeamColumnRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, team_id, name, position, wip_limit FROM team_columns
                 WHERE team_id = ?1 ORDER BY position ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![team_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, team_id, name, position, wip_limit) = row.map_err(BloraError::storage)?;
            out.push(TeamColumnRecord {
                id,
                team_id: blora_types::TeamId::parse(&team_id)?,
                name,
                position,
                wip_limit,
            });
        }
        Ok(out)
    }

    pub fn add_team_attachment(
        &self,
        task_id: &blora_types::TeamTaskId,
        name: &str,
        mime: &str,
        size: i64,
        sha256: &str,
        path: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO team_task_attachments
             (id, task_id, name, mime, size, sha256, path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                format!(
                    "att_{}",
                    Utc::now().timestamp_nanos_opt().unwrap_or_default()
                ),
                task_id.as_str(),
                name,
                mime,
                size,
                sha256,
                path,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_team_attachments(
        &self,
        task_id: &blora_types::TeamTaskId,
    ) -> Result<Vec<TeamAttachmentRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, name, mime, size, sha256, path, created_at
                 FROM team_task_attachments WHERE task_id = ?1 ORDER BY created_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![task_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, name, mime, size, sha256, path, created) = row.map_err(BloraError::storage)?;
            out.push(TeamAttachmentRecord {
                id,
                name,
                mime,
                size,
                sha256,
                path,
                created_at: parse_time(&created)?,
            });
        }
        Ok(out)
    }

    pub fn add_team_link(
        &self,
        task_id: &blora_types::TeamTaskId,
        kind: &str,
        target: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO team_task_links (id, task_id, kind, target, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                format!(
                    "lnk_{}",
                    Utc::now().timestamp_nanos_opt().unwrap_or_default()
                ),
                task_id.as_str(),
                kind,
                target,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_team_links(
        &self,
        task_id: &blora_types::TeamTaskId,
    ) -> Result<Vec<TeamLinkRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, target, created_at FROM team_task_links
                 WHERE task_id = ?1 ORDER BY created_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![task_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, kind, target, created) = row.map_err(BloraError::storage)?;
            out.push(TeamLinkRecord {
                id,
                kind,
                target,
                created_at: parse_time(&created)?,
            });
        }
        Ok(out)
    }

    pub fn list_team_comments(
        &self,
        task_id: &blora_types::TeamTaskId,
    ) -> Result<Vec<(String, String, DateTime<Utc>)>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT author, body, created_at FROM team_task_comments
                 WHERE task_id = ?1 ORDER BY created_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![task_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            let (author, body, created) = row.map_err(BloraError::storage)?;
            out.push((author, body, parse_time(&created)?));
        }
        Ok(out)
    }
}

fn canonical_workspace_path(workspace: &str) -> String {
    std::path::Path::new(workspace)
        .canonicalize()
        .unwrap_or_else(|_| std::path::Path::new(workspace).to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CreateSession, TeamColumnRecord, TeamRecord, TeamTaskRecord};
    use blora_events::{KnownPayload, NewEvent, TeamTaskUpdated};
    use blora_types::Mode;

    #[test]
    fn task_claim_is_compare_and_set() {
        let store = SqliteStore::open_in_memory().unwrap();
        let team = blora_types::TeamId::generate();
        let now = Utc::now();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "team".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        let first_agent = AgentId::generate();
        let second_agent = AgentId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                attempt: 0,
                max_attempts: 3,
                dispatch_agent_id: None,
                id: task.clone(),
                team_id: team,
                column_id: None,
                title: "claim me".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
            store
                .claim_team_task(&task, Some(first_agent.as_str()), None)
                .unwrap()
        );
        assert!(
            !store
                .claim_team_task(&task, Some(second_agent.as_str()), None)
                .unwrap()
        );
        assert_eq!(
            store
                .get_team_task(&task)
                .unwrap()
                .unwrap()
                .assignee_agent_id,
            Some(first_agent)
        );
    }

    #[test]
    fn team_task_event_paths_rollback_on_invalid_session_and_commit_once() {
        let store = SqliteStore::open_in_memory().unwrap();
        let owner = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let now = Utc::now();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: Some(owner.clone()),
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "atomic create claim delete".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        store
            .insert_team_column(&TeamColumnRecord {
                id: "ready".to_owned(),
                team_id: team.clone(),
                name: "Ready".to_owned(),
                position: 0,
                wip_limit: None,
            })
            .unwrap();
        store
            .insert_team_column(&TeamColumnRecord {
                id: "progress".to_owned(),
                team_id: team.clone(),
                name: "In Progress".to_owned(),
                position: 1,
                wip_limit: None,
            })
            .unwrap();
        let task = TeamTaskRecord {
            attempt: 0,
            max_attempts: 3,
            dispatch_agent_id: None,
            id: blora_types::TeamTaskId::generate(),
            team_id: team.clone(),
            column_id: Some("ready".to_owned()),
            title: "atomic".to_owned(),
            description: None,
            status: "ready".to_owned(),
            priority: 0,
            assignee_agent_id: None,
            depends_on_json: None,
            blocked_reason: None,
            review_state: None,
            heartbeat_at: None,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };
        let event = |status: &str, action: &str| {
            NewEvent::new(
                owner.clone(),
                KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                    task_id: task.id.clone(),
                    status: status.to_owned(),
                    action: action.to_owned(),
                    agent_id: None,
                    agent_session_id: None,
                    attempt: Some(0),
                    occurred_at: Some(now.to_rfc3339()),
                    result_summary: None,
                }),
            )
        };
        let invalid = || {
            NewEvent::new(
                SessionId::generate(),
                KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                    task_id: task.id.clone(),
                    status: "ready".to_owned(),
                    action: "invalid".to_owned(),
                    agent_id: None,
                    agent_session_id: None,
                    attempt: None,
                    occurred_at: None,
                    result_summary: None,
                }),
            )
        };
        assert!(store.insert_team_task_with_event(&task, invalid()).is_err());
        assert!(store.get_team_task(&task.id).unwrap().is_none());
        let envelope = store
            .insert_team_task_with_event(&task, event("ready", "create"))
            .unwrap();
        assert_eq!(store.load_events(&owner).unwrap().last(), Some(&envelope));

        let claimed = store
            .claim_team_task_with_event(
                &task.id,
                None,
                Some("progress"),
                event("in_progress", "claim"),
            )
            .unwrap()
            .unwrap();
        let claimed_task = store.get_team_task(&task.id).unwrap().unwrap();
        assert_eq!(claimed_task.status, "in_progress");
        assert_eq!(claimed_task.attempt, 1);
        assert_eq!(claimed_task.column_id.as_deref(), Some("progress"));
        assert_eq!(store.load_events(&owner).unwrap().last(), Some(&claimed));
        assert!(
            store
                .claim_team_task_with_event(&task.id, None, None, invalid())
                .unwrap()
                .is_none()
        );

        assert!(
            store
                .delete_team_task_with_event(&task.id, invalid())
                .is_err()
        );
        assert!(store.get_team_task(&task.id).unwrap().is_some());
        let deleted = store
            .delete_team_task_with_event(&task.id, event("deleted", "delete"))
            .unwrap()
            .unwrap();
        assert!(store.get_team_task(&task.id).unwrap().is_none());
        assert_eq!(store.load_events(&owner).unwrap().last(), Some(&deleted));
        let count = store
            .load_events(&owner)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "team.task.updated")
            .count();
        assert_eq!(count, 3);
    }

    #[test]
    fn restore_unclaimed_task_recovers_ready_column_and_attempt_budget() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "rollback".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        store
            .insert_team_column(&TeamColumnRecord {
                id: "ready".to_owned(),
                team_id: team.clone(),
                name: "Ready".to_owned(),
                position: 0,
                wip_limit: None,
            })
            .unwrap();
        store
            .insert_team_column(&TeamColumnRecord {
                id: "progress".to_owned(),
                team_id: team.clone(),
                name: "In Progress".to_owned(),
                position: 1,
                wip_limit: None,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                attempt: 1,
                max_attempts: 3,
                dispatch_agent_id: None,
                id: task.clone(),
                team_id: team,
                column_id: Some("ready".to_owned()),
                title: "rollback".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
            store
                .claim_team_task(&task, None, Some("progress"))
                .unwrap()
        );
        assert_eq!(store.get_team_task(&task).unwrap().unwrap().attempt, 2);
        assert!(store.restore_unclaimed_team_task(&task).unwrap());
        let restored = store.get_team_task(&task).unwrap().unwrap();
        assert_eq!(restored.status, "ready");
        assert_eq!(restored.column_id.as_deref(), Some("ready"));
        assert_eq!(restored.attempt, 1);
    }

    #[test]
    fn task_dispatch_reservation_is_compare_and_set() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "dispatch reservation".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                attempt: 0,
                max_attempts: 3,
                dispatch_agent_id: None,
                id: task.clone(),
                team_id: team,
                column_id: None,
                title: "reserved".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
        assert!(store.claim_team_task(&task, None, None).unwrap());
        assert!(!store.claim_team_task(&task, None, None).unwrap());
        let parent = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let agent = AgentId::generate();
        store
            .insert_agent(&crate::AgentRecord {
                id: agent.clone(),
                parent_session_id: parent.clone(),
                child_session_id: child.clone(),
                role: "worker".to_owned(),
                depth: 1,
                status: "running".to_owned(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        store.record_team_task_dispatch(&task, &agent).unwrap();
        assert!(
            store
                .record_team_task_dispatch(&task, &AgentId::generate())
                .is_err()
        );
    }

    #[test]
    fn task_dispatch_projection_and_event_commit_atomically() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "atomic dispatch".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                attempt: 0,
                max_attempts: 3,
                dispatch_agent_id: None,
                id: task.clone(),
                team_id: team.clone(),
                column_id: None,
                title: "dispatch atomically".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
        assert!(store.claim_team_task(&task, None, None).unwrap());
        let parent = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let agent = AgentId::generate();
        store
            .insert_agent(&crate::AgentRecord {
                id: agent.clone(),
                parent_session_id: parent.clone(),
                child_session_id: child,
                role: "worker".to_owned(),
                depth: 1,
                status: "running".to_owned(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let payload = KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
            task_id: task.clone(),
            status: "in_progress".to_owned(),
            action: "dispatch".to_owned(),
            agent_id: Some(agent.clone()),
            agent_session_id: None,
            attempt: Some(1),
            occurred_at: Some(now.to_rfc3339()),
            result_summary: None,
        });
        assert!(
            store
                .record_team_task_dispatch_with_event(
                    &task,
                    &agent,
                    NewEvent::new(SessionId::generate(), payload.clone()),
                )
                .is_err()
        );
        assert_eq!(
            store
                .get_team_task(&task)
                .unwrap()
                .unwrap()
                .dispatch_agent_id,
            None
        );
        let envelope = store
            .record_team_task_dispatch_with_event(
                &task,
                &agent,
                NewEvent::new(parent.clone(), payload),
            )
            .unwrap();
        let dispatched = store.get_team_task(&task).unwrap().unwrap();
        assert_eq!(dispatched.dispatch_agent_id, Some(agent.clone()));
        assert_eq!(dispatched.assignee_agent_id, Some(agent.clone()));
        let events = store.load_events(&parent).unwrap();
        assert_eq!(events.last(), Some(&envelope));
        assert_eq!(events.last().unwrap().event_type, "team.task.updated");
        let completion = KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
            task_id: task.clone(),
            status: "review".to_owned(),
            action: "worker_finished".to_owned(),
            agent_id: Some(agent.clone()),
            agent_session_id: None,
            attempt: Some(1),
            occurred_at: Some(Utc::now().to_rfc3339()),
            result_summary: Some("implementation complete".to_owned()),
        });
        let invalid_completion = NewEvent::new(
            SessionId::generate(),
            KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                task_id: task.clone(),
                status: "review".to_owned(),
                action: "worker_finished".to_owned(),
                agent_id: Some(agent.clone()),
                agent_session_id: None,
                attempt: Some(1),
                occurred_at: None,
                result_summary: None,
            }),
        );
        assert!(
            store
                .finish_agent_and_team_task_with_events(
                    &agent,
                    "completed",
                    Some("implementation complete"),
                    NewEvent::new(
                        parent.clone(),
                        KnownPayload::SubagentCompleted(blora_events::SubagentCompleted {
                            agent_id: agent.clone(),
                            summary: None,
                            input_tokens: 0,
                            output_tokens: 0,
                            turns: 0,
                        }),
                    ),
                    Some("review"),
                    Some(invalid_completion),
                    None,
                    Utc::now(),
                    Some(now),
                )
                .is_err()
        );
        assert_eq!(store.get_agent(&agent).unwrap().status, "running");
        assert_eq!(
            store.get_team_task(&task).unwrap().unwrap().status,
            "in_progress"
        );
        let agent_completion = KnownPayload::SubagentCompleted(blora_events::SubagentCompleted {
            agent_id: agent.clone(),
            summary: Some("implementation complete".to_owned()),
            input_tokens: 1,
            output_tokens: 2,
            turns: 1,
        });
        let (agent_event, completion_event) = store
            .finish_agent_and_team_task_with_events(
                &agent,
                "completed",
                Some("implementation complete"),
                NewEvent::new(parent.clone(), agent_completion),
                Some("review"),
                Some(NewEvent::new(parent.clone(), completion)),
                None,
                Utc::now(),
                Some(now),
            )
            .unwrap();
        let agent_event = agent_event.unwrap();
        let completion_event = completion_event.unwrap();
        assert_eq!(store.get_agent(&agent).unwrap().status, "completed");
        let updated = store.get_team_task(&task).unwrap().unwrap();
        assert_eq!(updated.status, "review");
        assert_eq!(updated.dispatch_agent_id, Some(agent.clone()));
        assert!(updated.completed_at.is_none());
        let events = store.load_events(&parent).unwrap();
        assert_eq!(events.last(), Some(&completion_event));
        assert_eq!(events[events.len() - 2], agent_event);
        assert_eq!(
            events.last().unwrap().payload["result_summary"],
            "implementation complete"
        );
        assert!(
            store
                .finish_agent_and_team_task_with_events(
                    &agent,
                    "completed",
                    Some("implementation complete"),
                    NewEvent::new(
                        parent.clone(),
                        KnownPayload::SubagentCompleted(blora_events::SubagentCompleted {
                            agent_id: agent.clone(),
                            summary: None,
                            input_tokens: 0,
                            output_tokens: 0,
                            turns: 0,
                        })
                    ),
                    Some("review"),
                    Some(NewEvent::new(
                        parent,
                        KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                            task_id: task.clone(),
                            status: "review".to_owned(),
                            action: "worker_finished".to_owned(),
                            agent_id: Some(agent.clone()),
                            agent_session_id: None,
                            attempt: Some(1),
                            occurred_at: Some(Utc::now().to_rfc3339()),
                            result_summary: None,
                        })
                    )),
                    None,
                    Utc::now(),
                    None,
                )
                .unwrap()
                .0
                .is_none()
        );
    }

    #[test]
    fn task_status_retry_and_cancel_projection_commit_with_events() {
        let store = SqliteStore::open_in_memory().unwrap();
        let session = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let team = blora_types::TeamId::generate();
        let now = Utc::now();
        store
            .insert_team(&TeamRecord {
                owner_session_id: Some(session.clone()),
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "atomic mutations".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                attempt: 0,
                max_attempts: 3,
                dispatch_agent_id: None,
                id: task.clone(),
                team_id: team,
                column_id: None,
                title: "mutate atomically".to_owned(),
                description: None,
                status: "ready".to_owned(),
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

        let event = |status: &str, action: &str| {
            NewEvent::new(
                session.clone(),
                KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                    task_id: task.clone(),
                    status: status.to_owned(),
                    action: action.to_owned(),
                    agent_id: None,
                    agent_session_id: None,
                    attempt: None,
                    occurred_at: Some(Utc::now().to_rfc3339()),
                    result_summary: None,
                }),
            )
        };
        let invalid_session_event = || {
            NewEvent::new(
                SessionId::generate(),
                KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                    task_id: task.clone(),
                    status: "blocked".to_owned(),
                    action: "test".to_owned(),
                    agent_id: None,
                    agent_session_id: None,
                    attempt: None,
                    occurred_at: None,
                    result_summary: None,
                }),
            )
        };

        assert!(
            store
                .set_team_task_status_with_event(
                    &task,
                    "blocked",
                    None,
                    None,
                    Some("waiting"),
                    None,
                    invalid_session_event()
                )
                .is_err()
        );
        assert_eq!(store.get_team_task(&task).unwrap().unwrap().status, "ready");
        let moved = store
            .set_team_task_status_with_event(
                &task,
                "failed",
                None,
                None,
                None,
                None,
                event("failed", "move"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            store.get_team_task(&task).unwrap().unwrap().status,
            "failed"
        );
        assert_eq!(store.load_events(&session).unwrap().last(), Some(&moved));

        assert!(
            store
                .retry_team_task_with_event(&task, None, invalid_session_event())
                .is_err()
        );
        assert_eq!(
            store.get_team_task(&task).unwrap().unwrap().status,
            "failed"
        );
        let retried = store
            .retry_team_task_with_event(&task, None, event("ready", "retry"))
            .unwrap()
            .unwrap();
        assert_eq!(store.get_team_task(&task).unwrap().unwrap().status, "ready");
        assert_eq!(store.load_events(&session).unwrap().last(), Some(&retried));

        assert!(
            store
                .cancel_team_task_with_event(&task, invalid_session_event())
                .is_err()
        );
        assert_eq!(store.get_team_task(&task).unwrap().unwrap().status, "ready");
        let cancelled = store
            .cancel_team_task_with_event(&task, event("cancelled", "cancel"))
            .unwrap()
            .unwrap();
        assert_eq!(
            store.get_team_task(&task).unwrap().unwrap().status,
            "cancelled"
        );
        assert_eq!(
            store.load_events(&session).unwrap().last(),
            Some(&cancelled)
        );
    }

    #[test]
    fn stale_dispatch_recovery_marks_tasks_interrupted_and_releases_agent() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "stale".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let parent = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let agent = AgentId::generate();
        store
            .insert_agent(&crate::AgentRecord {
                id: agent.clone(),
                parent_session_id: parent.clone(),
                child_session_id: child.clone(),
                role: "worker".to_owned(),
                depth: 1,
                status: "running".to_owned(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
                id: task.clone(),
                team_id: team,
                column_id: None,
                title: "worker task".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
        assert!(store.claim_team_task(&task, None, None).unwrap());
        store.record_team_task_dispatch(&task, &agent).unwrap();
        let recovered = store
            .reconcile_stale_team_dispatches(Utc::now() + chrono::Duration::seconds(1))
            .unwrap();
        assert_eq!(
            recovered,
            vec![(
                task.clone(),
                agent.clone(),
                parent.clone(),
                child.clone(),
                1
            )]
        );
        let record = store.get_team_task(&task).unwrap().unwrap();
        assert_eq!(record.status, "interrupted");
        assert_eq!(record.dispatch_agent_id, None);
        let recovery_events = store
            .load_events(&parent)
            .unwrap()
            .into_iter()
            .filter(|event| {
                event.event_type == "team.task.updated"
                    && event.payload["action"] == "stale_dispatch_recovered"
                    && event.payload["task_id"] == serde_json::json!(task.as_str())
                    && event.payload["agent_id"] == serde_json::json!(agent.as_str())
            })
            .count();
        assert_eq!(recovery_events, 1);
        assert!(
            store
                .reconcile_stale_team_dispatches(Utc::now() + chrono::Duration::seconds(1))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn stale_dispatch_recovery_prefers_team_owner_session() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let owner = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let parent = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: Some(owner.clone()),
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "owner recovery".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let agent = AgentId::generate();
        store
            .insert_agent(&crate::AgentRecord {
                id: agent.clone(),
                parent_session_id: parent.clone(),
                child_session_id: child.clone(),
                role: "worker".to_owned(),
                depth: 1,
                status: "running".to_owned(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
                id: task.clone(),
                team_id: team,
                column_id: None,
                title: "owner task".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
        assert!(store.claim_team_task(&task, None, None).unwrap());
        store.record_team_task_dispatch(&task, &agent).unwrap();
        let recovered = store
            .reconcile_stale_team_dispatches(Utc::now() + chrono::Duration::seconds(1))
            .unwrap();
        assert_eq!(
            recovered,
            vec![(
                task.clone(),
                agent.clone(),
                parent.clone(),
                child.clone(),
                1
            )]
        );
        let owner_events = store
            .load_events(&owner)
            .unwrap()
            .into_iter()
            .filter(|event| {
                event.event_type == "team.task.updated"
                    && event.payload["action"] == "stale_dispatch_recovered"
            })
            .count();
        assert_eq!(owner_events, 1);
        let parent_events = store
            .load_events(&parent)
            .unwrap()
            .into_iter()
            .filter(|event| event.event_type == "team.task.updated")
            .count();
        assert_eq!(parent_events, 0);
    }

    #[test]
    fn dispatch_provenance_is_active_only_during_agent_work_and_review() {
        let store = SqliteStore::open_in_memory().unwrap();
        let session = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let team = blora_types::TeamId::generate();
        let agent = AgentId::generate();
        let task = blora_types::TeamTaskId::generate();
        let now = Utc::now();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "team".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        store
            .insert_team_column(&TeamColumnRecord {
                id: "review".to_owned(),
                team_id: team.clone(),
                name: "Review".to_owned(),
                position: 0,
                wip_limit: None,
            })
            .unwrap();
        let child = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: Some(session.clone()),
            })
            .unwrap();
        store
            .insert_agent(&crate::AgentRecord {
                id: agent.clone(),
                parent_session_id: session,
                child_session_id: child,
                role: "worker".to_owned(),
                depth: 1,
                status: "running".to_owned(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
                id: task.clone(),
                team_id: team.clone(),
                column_id: None,
                title: "task".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
        store
            .set_team_task_status(&task, "in_progress", None, None, None, None)
            .unwrap();
        store.record_team_task_dispatch(&task, &agent).unwrap();
        assert_eq!(
            store.team_agent_ids("/tmp").unwrap(),
            [(team.clone(), agent.clone())]
        );
        store
            .set_team_task_status(&task, "review", Some("review"), None, None, None)
            .unwrap();
        assert_eq!(store.team_agent_ids("/tmp").unwrap(), [(team, agent)]);
        store
            .set_team_task_status(&task, "done", None, None, None, None)
            .unwrap();
        assert!(store.team_agent_ids("/tmp").unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn team_agent_ids_matches_symlinked_workspace_paths() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-workspace");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link-workspace");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let real_str = real.to_string_lossy().into_owned();
        let link_str = link.to_string_lossy().into_owned();

        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let session = store
            .create_session(CreateSession {
                title: None,
                workspace_path: link_str.clone(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: link_str.clone(),
                name: "team".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let agent = AgentId::generate();
        let child = store
            .create_session(CreateSession {
                title: None,
                workspace_path: link_str.clone(),
                mode: Mode::Code,
                parent_session_id: Some(session.clone()),
            })
            .unwrap();
        store
            .insert_agent(&crate::AgentRecord {
                id: agent.clone(),
                parent_session_id: session,
                child_session_id: child,
                role: "worker".to_owned(),
                depth: 1,
                status: "running".to_owned(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
                id: task.clone(),
                team_id: team.clone(),
                column_id: None,
                title: "task".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
        store
            .set_team_task_status(&task, "in_progress", None, None, None, None)
            .unwrap();
        store.record_team_task_dispatch(&task, &agent).unwrap();

        // Canonical path (/private/var on macOS, canonical tempdir here) must
        // still match rows stored under the uncanonicalized symlink path.
        assert_eq!(store.team_agent_ids(&real_str).unwrap(), [(team, agent)]);
    }

    #[test]
    fn team_task_lookup_prefers_active_dispatch_and_falls_back_to_assignee() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let team = blora_types::TeamId::generate();
        let agent = AgentId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: None,
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "lookup".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let historical = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 1,
                max_attempts: 3,
                id: historical.clone(),
                team_id: team.clone(),
                column_id: None,
                title: "historical".to_owned(),
                description: None,
                status: "interrupted".to_owned(),
                priority: 0,
                assignee_agent_id: Some(agent.clone()),
                depends_on_json: None,
                blocked_reason: Some("worker interrupted".to_owned()),
                review_state: None,
                heartbeat_at: None,
                created_at: now,
                updated_at: now + chrono::Duration::seconds(1),
                completed_at: None,
            })
            .unwrap();
        let active = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: Some(agent.clone()),
                attempt: 1,
                max_attempts: 3,
                id: active.clone(),
                team_id: team,
                column_id: None,
                title: "active".to_owned(),
                description: None,
                status: "in_progress".to_owned(),
                priority: 0,
                assignee_agent_id: Some(agent.clone()),
                depends_on_json: None,
                blocked_reason: None,
                review_state: None,
                heartbeat_at: None,
                created_at: now,
                updated_at: now,
                completed_at: None,
            })
            .unwrap();
        assert_eq!(
            store.get_team_task_for_agent(&agent).unwrap().unwrap().id,
            active
        );
        store
            .set_team_task_status(&active, "review", None, None, None, None)
            .unwrap();
        store
            .set_team_task_status(&active, "done", None, None, None, None)
            .unwrap();
        let fallback = store.get_team_task_for_agent(&agent).unwrap().unwrap();
        assert_eq!(fallback.id, historical);
        assert_eq!(fallback.status, "interrupted");
        assert_eq!(fallback.assignee_agent_id, Some(agent));
    }

    #[test]
    fn interrupted_completion_atomically_updates_agent_task_and_events() {
        let store = SqliteStore::open_in_memory().unwrap();
        let now = Utc::now();
        let parent = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&TeamRecord {
                owner_session_id: Some(parent.clone()),
                id: team.clone(),
                workspace_path: "/tmp".to_owned(),
                name: "interrupted completion".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let agent = AgentId::generate();
        store
            .insert_agent(&crate::AgentRecord {
                id: agent.clone(),
                parent_session_id: parent.clone(),
                child_session_id: child.clone(),
                role: "worker".to_owned(),
                depth: 1,
                status: "running".to_owned(),
                budget_turns: 1,
                workspace_read_only: false,
                summary: None,
                summary_delivered: false,
                owner_pid: None,
                cancel_requested: false,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&TeamTaskRecord {
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
                id: task.clone(),
                team_id: team,
                column_id: None,
                title: "interrupted task".to_owned(),
                description: None,
                status: "ready".to_owned(),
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
        assert!(store.claim_team_task(&task, None, None).unwrap());
        store.record_team_task_dispatch(&task, &agent).unwrap();
        let agent_payload = KnownPayload::SubagentFailed(blora_events::SubagentFailed {
            agent_id: agent.clone(),
            error: "interrupted".to_owned(),
            status: Some("interrupted".to_owned()),
        });
        let team_payload = |status: &str| {
            NewEvent::new(
                parent.clone(),
                KnownPayload::TeamTaskUpdated(TeamTaskUpdated {
                    task_id: task.clone(),
                    status: status.to_owned(),
                    action: "worker_finished".to_owned(),
                    agent_id: Some(agent.clone()),
                    agent_session_id: Some(child.clone()),
                    attempt: Some(1),
                    occurred_at: Some(now.to_rfc3339()),
                    result_summary: Some("interrupted".to_owned()),
                }),
            )
        };
        let (agent_event, team_event) = store
            .finish_agent_and_team_task_with_events(
                &agent,
                "interrupted",
                Some("interrupted"),
                NewEvent::new(parent.clone(), agent_payload.clone()),
                Some("interrupted"),
                Some(team_payload("interrupted")),
                None,
                Utc::now(),
                Some(now),
            )
            .unwrap();
        assert!(agent_event.is_some());
        assert!(team_event.is_some());
        let finished_agent = store.get_agent(&agent).unwrap();
        assert_eq!(finished_agent.status, "interrupted");
        let finished_task = store.get_team_task(&task).unwrap().unwrap();
        assert_eq!(finished_task.status, "interrupted");
        assert_eq!(finished_task.dispatch_agent_id, None);
        assert_eq!(finished_task.assignee_agent_id, Some(agent.clone()));
        assert_eq!(
            finished_task.blocked_reason.as_deref(),
            Some("worker interrupted")
        );
        let event_count = store
            .load_events(&parent)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "team.task.updated")
            .count();
        assert_eq!(event_count, 1);
        let (again_agent, again_team) = store
            .finish_agent_and_team_task_with_events(
                &agent,
                "interrupted",
                Some("interrupted"),
                NewEvent::new(parent.clone(), agent_payload),
                Some("interrupted"),
                Some(team_payload("interrupted")),
                None,
                Utc::now(),
                None,
            )
            .unwrap();
        assert!(again_agent.is_none());
        assert!(again_team.is_none());
        assert_eq!(
            store
                .load_events(&parent)
                .unwrap()
                .iter()
                .filter(|event| event.event_type == "team.task.updated")
                .count(),
            1
        );
    }
}
