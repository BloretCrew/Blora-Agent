use super::*;

impl SqliteStore {
    pub fn insert_agent(&self, record: &AgentRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO agents (
                id, parent_session_id, child_session_id, role, depth, status,
                budget_turns, summary, summary_delivered, owner_pid, cancel_requested, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                record.id.as_str(),
                record.parent_session_id.as_str(),
                record.child_session_id.as_str(),
                record.role,
                record.depth as i64,
                record.status,
                record.budget_turns as i64,
                record.summary,
                i64::from(record.summary_delivered),
                record.owner_pid.map(i64::from),
                i64::from(record.cancel_requested),
                record.created_at.to_rfc3339(),
                record.updated_at.to_rfc3339(),
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn try_insert_running_agent(&self, record: &AgentRecord, max: u32) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM agents WHERE parent_session_id = ?1 AND status = 'running'",
                params![record.parent_session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(BloraError::storage)?;
        if count >= i64::from(max) {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO agents (id,parent_session_id,child_session_id,role,depth,status,budget_turns,summary,summary_delivered,owner_pid,cancel_requested,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,'running',?6,?7,?8,?9,?10,?11,?12)",
            params![record.id.as_str(), record.parent_session_id.as_str(), record.child_session_id.as_str(), record.role,
                i64::from(record.depth), i64::from(record.budget_turns), record.summary, i64::from(record.summary_delivered),
                record.owner_pid.map(i64::from), i64::from(record.cancel_requested), record.created_at.to_rfc3339(), record.updated_at.to_rfc3339()],
        ).map_err(BloraError::storage)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(true)
    }

    /// Atomically reclaim a terminal agent for one new background run.
    /// Returns false if another caller already resumed or finished it.
    pub fn resume_agent_if_terminal(
        &self,
        agent_id: &AgentId,
        owner_pid: u32,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE agents SET status = 'running', summary = NULL, owner_pid = ?1,
                    cancel_requested = 0, updated_at = ?2
                 WHERE id = ?3 AND status != 'running'",
                params![i64::from(owner_pid), now.to_rfc3339(), agent_id.as_str()],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn update_agent(
        &self,
        agent_id: &AgentId,
        status: &str,
        summary: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE agents SET status = ?1, summary = ?2,
                summary_delivered = CASE WHEN ?2 IS NULL THEN summary_delivered ELSE 0 END,
                updated_at = ?3 WHERE id = ?4",
            params![status, summary, now.to_rfc3339(), agent_id.as_str()],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn mark_agent_delivered(&self, agent_id: &AgentId) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE agents SET summary_delivered = 1 WHERE id = ?1",
            params![agent_id.as_str()],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn request_agent_cancel(&self, agent_id: &AgentId) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE agents SET cancel_requested=1 WHERE id=?1 AND status='running'",
                params![agent_id.as_str()],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn agent_cancel_requested(&self, agent_id: &AgentId) -> Result<bool> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT cancel_requested FROM agents WHERE id=?1",
                params![agent_id.as_str()],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )
            .optional()
            .map_err(BloraError::storage)?
            .unwrap_or(false))
    }

    pub fn list_cancel_requested_agents(&self) -> Result<Vec<AgentRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT id FROM agents WHERE cancel_requested=1 AND status='running' ORDER BY created_at").map_err(BloraError::storage)?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(BloraError::storage)?;
        let ids = ids
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(BloraError::storage)?;
        drop(stmt);
        drop(conn);
        ids.into_iter()
            .map(|id| self.get_agent(&AgentId::parse(&id)?))
            .collect()
    }

    pub fn list_running_agents(&self) -> Result<Vec<AgentRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id FROM agents WHERE status='running' ORDER BY created_at")
            .map_err(BloraError::storage)?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(BloraError::storage)?;
        let ids = ids
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(BloraError::storage)?;
        drop(stmt);
        drop(conn);
        ids.into_iter()
            .map(|id| self.get_agent(&AgentId::parse(&id)?))
            .collect()
    }

    pub fn agent_for_child_session(&self, child: &SessionId) -> Result<Option<AgentRecord>> {
        let conn = self.lock();
        let id = conn
            .query_row(
                "SELECT id FROM agents WHERE child_session_id=?1",
                params![child.as_str()],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        drop(conn);
        id.map(|id| self.get_agent(&AgentId::parse(&id)?))
            .transpose()
    }

    pub fn finish_agent_if_running(
        &self,
        id: &AgentId,
        status: &str,
        summary: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let conn = self.lock();
        let changed = conn.execute("UPDATE agents SET status=?2, summary=?3, summary_delivered=CASE WHEN ?3 IS NULL THEN summary_delivered ELSE 0 END, cancel_requested=0, updated_at=?4 WHERE id=?1 AND status='running'", params![id.as_str(), status, summary, now.to_rfc3339()]).map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn finish_agent_with_event(
        &self,
        id: &AgentId,
        status: &str,
        summary: Option<&str>,
        payload: KnownPayload,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        let row: Option<String> = tx
            .query_row(
                "SELECT parent_session_id FROM agents WHERE id=?1 AND status='running'",
                params![id.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        let Some(parent) = row else {
            tx.commit().map_err(BloraError::storage)?;
            return Ok(false);
        };
        tx.execute("UPDATE agents SET status=?2, summary=?3, summary_delivered=CASE WHEN ?3 IS NULL THEN summary_delivered ELSE 0 END, cancel_requested=0, updated_at=?4 WHERE id=?1", params![id.as_str(),status,summary,now.to_rfc3339()]).map_err(BloraError::storage)?;
        let session = SessionId::parse(&parent)?;
        let seq = crate::sqlite::event_store::next_sequence(&tx, &session)?;
        let envelope = EventEnvelope::from_new(NewEvent::new(session, payload), seq, &self.clock)?;
        envelope.validate()?;
        crate::sqlite::event_store::insert_event(&tx, &envelope)?;
        crate::sqlite::event_store::apply_denormalized(&tx, &envelope)?;
        crate::search::index_event(&tx, &envelope)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(true)
    }

    pub fn running_child_count(&self, parent: &SessionId) -> Result<u32> {
        let conn = self.lock();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM agents WHERE parent_session_id = ?1 AND status = 'running'",
                params![parent.as_str()],
                |row| row.get(0),
            )
            .map_err(BloraError::storage)?;
        Ok(u32::try_from(count).unwrap_or(0))
    }

    pub fn get_agent(&self, agent_id: &AgentId) -> Result<AgentRecord> {
        let agents = self.list_agents_filtered(Some(agent_id), None)?;
        agents
            .into_iter()
            .next()
            .ok_or_else(|| BloraError::Other(format!("agent not found: {agent_id}")))
    }

    fn list_agents_filtered(
        &self,
        agent_id: Option<&AgentId>,
        parent: Option<&SessionId>,
    ) -> Result<Vec<AgentRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, parent_session_id, child_session_id, role, depth, status,
                        budget_turns, summary, summary_delivered, owner_pid, cancel_requested, created_at, updated_at
                 FROM agents
                 WHERE (?1 IS NULL OR id = ?1) AND (?2 IS NULL OR parent_session_id = ?2)
                 ORDER BY created_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![agent_id.map(AgentId::as_str), parent.map(SessionId::as_str)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, i64>(8)? != 0,
                        row.get::<_, Option<i64>>(9)?,
                        row.get::<_, i64>(10)? != 0,
                        row.get::<_, String>(11)?,
                        row.get::<_, String>(12)?,
                    ))
                },
            )
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            let (
                id,
                parent_id,
                child,
                role,
                depth,
                status,
                budget,
                summary,
                delivered,
                owner_pid,
                cancel_requested,
                created,
                updated,
            ) = row.map_err(BloraError::storage)?;
            out.push(AgentRecord {
                id: AgentId::parse(&id)?,
                parent_session_id: SessionId::parse(&parent_id)?,
                child_session_id: SessionId::parse(&child)?,
                role,
                depth: u32::try_from(depth).unwrap_or(0),
                status,
                budget_turns: u32::try_from(budget).unwrap_or(0),
                summary,
                summary_delivered: delivered,
                owner_pid: owner_pid.and_then(|pid| u32::try_from(pid).ok()),
                cancel_requested,
                created_at: parse_time(&created)?,
                updated_at: parse_time(&updated)?,
            });
        }
        Ok(out)
    }

    pub fn list_agents(&self, parent: &SessionId) -> Result<Vec<AgentRecord>> {
        self.list_agents_filtered(None, Some(parent))
    }
}
