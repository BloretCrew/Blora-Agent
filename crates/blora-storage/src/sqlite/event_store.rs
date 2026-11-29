use super::*;

pub(super) struct EventRow {
    pub(super) event_id: String,
    pub(super) schema_version: i64,
    pub(super) session_id: String,
    pub(super) run_id: Option<String>,
    pub(super) turn_id: Option<String>,
    pub(super) parent_event_id: Option<String>,
    pub(super) causation_id: Option<String>,
    pub(super) sequence: i64,
    pub(super) timestamp: String,
    pub(super) actor: String,
    pub(super) visibility: String,
    pub(super) event_type: String,
    pub(super) payload: String,
    pub(super) metadata: String,
}

impl EventRow {
    pub(super) fn into_envelope(self) -> Result<EventEnvelope> {
        Ok(EventEnvelope {
            event_id: EventId::parse(&self.event_id)?,
            schema_version: u32::try_from(self.schema_version).unwrap_or(SCHEMA_VERSION),
            session_id: SessionId::parse(&self.session_id)?,
            run_id: self.run_id.as_deref().map(RunId::parse).transpose()?,
            turn_id: self.turn_id.as_deref().map(TurnId::parse).transpose()?,
            parent_event_id: self
                .parent_event_id
                .as_deref()
                .map(EventId::parse)
                .transpose()?,
            causation_id: self
                .causation_id
                .as_deref()
                .map(EventId::parse)
                .transpose()?,
            sequence: u64::try_from(self.sequence).unwrap_or(0),
            timestamp: parse_time(&self.timestamp)?,
            actor: Actor::parse(&self.actor)?,
            visibility: Visibility::parse(&self.visibility)?,
            event_type: self.event_type,
            payload: serde_json::from_str(&self.payload).map_err(BloraError::storage)?,
            metadata: serde_json::from_str(&self.metadata).unwrap_or_else(|_| BTreeMap::new()),
        })
    }
}

pub(super) fn insert_event(tx: &rusqlite::Transaction<'_>, event: &EventEnvelope) -> Result<()> {
    tx.execute(
        "INSERT INTO events (
            session_id, sequence, event_id, schema_version, run_id, turn_id,
            parent_event_id, causation_id, timestamp, actor, visibility,
            event_type, payload, metadata
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            event.session_id.as_str(),
            event.sequence as i64,
            event.event_id.as_str(),
            event.schema_version as i64,
            event.run_id.as_ref().map(RunId::as_str),
            event.turn_id.as_ref().map(TurnId::as_str),
            event.parent_event_id.as_ref().map(EventId::as_str),
            event.causation_id.as_ref().map(EventId::as_str),
            event.timestamp.to_rfc3339(),
            event.actor.as_str(),
            event.visibility.as_str(),
            event.event_type,
            serde_json::to_string(&event.payload).map_err(BloraError::storage)?,
            serde_json::to_string(&event.metadata).map_err(BloraError::storage)?,
        ],
    )
    .map_err(BloraError::storage)?;
    Ok(())
}

pub(super) fn next_sequence(tx: &rusqlite::Transaction<'_>, session_id: &SessionId) -> Result<u64> {
    let max: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE session_id = ?1",
            params![session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(BloraError::storage)?;
    Ok(u64::try_from(max).unwrap_or(0) + 1)
}

pub(super) fn session_exists(tx: &rusqlite::Transaction<'_>, session_id: &SessionId) -> Result<()> {
    let found: Option<String> = tx
        .query_row(
            "SELECT id FROM sessions WHERE id = ?1",
            params![session_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(BloraError::storage)?;
    if found.is_none() {
        return Err(BloraError::SessionNotFound(session_id.to_string()));
    }
    Ok(())
}

pub(super) fn apply_denormalized(
    tx: &rusqlite::Transaction<'_>,
    event: &EventEnvelope,
) -> Result<()> {
    tx.execute(
        "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
        params![event.timestamp.to_rfc3339(), event.session_id.as_str()],
    )
    .map_err(BloraError::storage)?;

    if let Some(payload) = event.decode_payload()? {
        match payload {
            KnownPayload::SessionTitleChanged(changed) => {
                tx.execute(
                    "UPDATE sessions SET title = ?1 WHERE id = ?2",
                    params![changed.title, event.session_id.as_str()],
                )
                .map_err(BloraError::storage)?;
            }
            KnownPayload::SessionArchived(_) => {
                tx.execute(
                    "UPDATE sessions SET status = 'archived', updated_at = ?1 WHERE id = ?2",
                    params![event.timestamp.to_rfc3339(), event.session_id.as_str()],
                )
                .map_err(BloraError::storage)?;
            }
            KnownPayload::UsageRecorded(usage) => {
                tx.execute(
                    "INSERT INTO provider_usage (session_id, run_id, input_tokens, output_tokens, cached_tokens, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        event.session_id.as_str(),
                        event.run_id.as_ref().map(RunId::as_str),
                        usage.input_tokens as i64,
                        usage.output_tokens as i64,
                        usage.cached_tokens as i64,
                        event.timestamp.to_rfc3339(),
                    ],
                )
                .map_err(BloraError::storage)?;
            }
            _ => {}
        }
    }

    if let Some(KnownPayload::RunCreated(created)) = event.decode_payload()? {
        let run_id = event
            .run_id
            .as_ref()
            .ok_or_else(|| BloraError::event("run.created requires run_id"))?;
        tx.execute(
            "INSERT INTO runs (id, session_id, status, mode, model, cancel_requested, created_at, updated_at)
             VALUES (?1, ?2, 'queued', ?3, ?4, 0, ?5, ?6)",
            params![
                run_id.as_str(),
                event.session_id.as_str(),
                created.mode.as_str(),
                created.model,
                event.timestamp.to_rfc3339(),
                event.timestamp.to_rfc3339(),
            ],
        )
        .map_err(BloraError::storage)?;
        return Ok(());
    }

    if let Some(run_id) = &event.run_id {
        if let Some(payload) = event.decode_payload()? {
            if matches!(payload, KnownPayload::RunCancelRequested(_)) {
                tx.execute(
                    "UPDATE runs SET cancel_requested = 1, updated_at = ?1 WHERE id = ?2",
                    params![event.timestamp.to_rfc3339(), run_id.as_str()],
                )
                .map_err(BloraError::storage)?;
            }
            if let Some(status) = status_from_payload(&payload) {
                tx.execute(
                    "UPDATE runs SET status = ?1, updated_at = ?2 WHERE id = ?3",
                    params![status, event.timestamp.to_rfc3339(), run_id.as_str()],
                )
                .map_err(BloraError::storage)?;
            }
        }
    }
    Ok(())
}

pub(super) fn status_from_payload(payload: &KnownPayload) -> Option<&'static str> {
    match payload {
        KnownPayload::RunStarted(_) | KnownPayload::ApprovalResolved(_) => Some("running"),
        KnownPayload::RunPaused(_) => Some("paused"),
        KnownPayload::ApprovalRequested(_) => Some("waiting_approval"),
        KnownPayload::ContextCompactionStarted(_) => Some("compacting"),
        KnownPayload::ContextCompactionCompleted(_) => Some("running"),
        KnownPayload::RunCompleted(_) => Some("completed"),
        KnownPayload::RunFailed(_) => Some("failed"),
        KnownPayload::RunCancelled(_) => Some("cancelled"),
        _ => None,
    }
}
