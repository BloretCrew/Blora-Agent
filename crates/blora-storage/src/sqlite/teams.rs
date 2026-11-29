use super::*;

impl SqliteStore {
    pub fn insert_team(&self, team: &TeamRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO teams (id, workspace_path, name, description, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                team.id.as_str(),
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
                "SELECT id, workspace_path, name, description, created_at, updated_at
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
            "SELECT id, workspace_path, name, description, created_at, updated_at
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
        let conn = self.lock();
        conn.execute(
            "INSERT INTO team_tasks
             (id, team_id, column_id, title, description, status, priority, assignee_agent_id,
              depends_on_json, blocked_reason, review_state, heartbeat_at, created_at, updated_at, completed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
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
                task.completed_at.map(|time| time.to_rfc3339())
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_team_tasks(&self, team_id: &blora_types::TeamId) -> Result<Vec<TeamTaskRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, team_id, column_id, title, description, status, priority, assignee_agent_id,
                        depends_on_json, blocked_reason, review_state, heartbeat_at, created_at,
                        updated_at, completed_at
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
                    updated_at, completed_at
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
        let conn = self.lock();
        let now = Utc::now().to_rfc3339();
        let completed_at = matches!(status, "done" | "cancelled").then(|| now.clone());
        let changed = conn
            .execute(
                "UPDATE team_tasks SET
                    status = ?2,
                    column_id = COALESCE(?3, column_id),
                    assignee_agent_id = COALESCE(?4, assignee_agent_id),
                    blocked_reason = ?5,
                    review_state = COALESCE(?6, review_state),
                    completed_at = ?7,
                    updated_at = ?8
                 WHERE id = ?1",
                params![
                    id.as_str(),
                    status,
                    column_id,
                    assignee,
                    blocked_reason,
                    review_state,
                    completed_at,
                    now
                ],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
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
