// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use crate::{AgentRecord, CreateTask, TaskRecord};
use blora_content::AttachmentRef;
use blora_events::{EventEnvelope, KnownPayload, NewEvent, SessionCreated};
use blora_session::{SessionProjection, rebuild};
use blora_types::{
    Actor, AgentId, ArtifactId, BloraError, Clock, EventId, Mode, Result, RunId, SCHEMA_VERSION,
    SessionId, SessionStatus, SystemClock, TaskId, TaskStatus, TurnId, Visibility,
};
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA_SQL: &str = include_str!("schema.sql");

#[derive(Clone, Debug)]
pub struct CreateSession {
    pub title: Option<String>,
    pub workspace_path: String,
    pub mode: Mode,
    pub parent_session_id: Option<SessionId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRequestRecord {
    pub session_id: SessionId,
    pub request_id: String,
    pub prompt_hash: String,
    pub run_id: Option<String>,
    pub status: String,
    pub accepted_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub struct MemoryRecord {
    pub workspace_path: String,
    pub key: String,
    pub value: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct ArtifactRecord {
    pub id: ArtifactId,
    pub session_id: SessionId,
    pub kind: String,
    pub path: Option<String>,
    pub content: Option<String>,
    pub title: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub version: u32,
    pub metadata: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct GoalRecord {
    pub id: blora_types::GoalId,
    pub session_id: SessionId,
    pub parent_goal_id: Option<blora_types::GoalId>,
    pub title: String,
    pub description: Option<String>,
    pub status: String,
    pub priority: i64,
    pub progress: i64,
    pub due_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct TeamRecord {
    pub id: blora_types::TeamId,
    pub workspace_path: String,
    pub name: String,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct TeamTaskRecord {
    pub id: blora_types::TeamTaskId,
    pub team_id: blora_types::TeamId,
    pub column_id: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub status: String,
    pub priority: i64,
    pub assignee_agent_id: Option<AgentId>,
    pub depends_on_json: Option<String>,
    pub blocked_reason: Option<String>,
    pub review_state: Option<String>,
    pub heartbeat_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
pub struct WorkflowRecord {
    pub id: blora_types::WorkflowId,
    pub session_id: SessionId,
    pub name: String,
    pub definition_json: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct WorkflowRunRecord {
    pub id: blora_types::WorkflowRunId,
    pub workflow_id: blora_types::WorkflowId,
    pub status: String,
    pub current_step: i64,
    pub state_json: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
pub struct TeamColumnRecord {
    pub id: String,
    pub team_id: blora_types::TeamId,
    pub name: String,
    pub position: i64,
    pub wip_limit: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct TeamAttachmentRecord {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: i64,
    pub sha256: String,
    pub path: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct TeamLinkRecord {
    pub id: String,
    pub kind: String,
    pub target: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default)]
pub struct UsageTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
}

/// One model’s token totals on one UTC day in one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageSample {
    pub day: NaiveDate,
    pub model: String,
    pub session_id: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
}

/// Session lifetime used for streak and duration stats.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSpan {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Recorded usage and session lifetimes for the context-usage pages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageActivity {
    pub samples: Vec<UsageSample>,
    pub sessions: Vec<SessionSpan>,
}

#[derive(Clone, Debug)]
pub struct SessionSummary {
    pub id: SessionId,
    pub title: Option<String>,
    pub workspace_path: String,
    pub mode: Mode,
    pub status: SessionStatus,
    pub updated_at: DateTime<Utc>,
    pub last_sequence: u64,
    pub latest_run_status: Option<String>,
}

pub struct SqliteStore {
    conn: Mutex<Connection>,
    clock: SystemClock,
    _owner_lock: Option<std::fs::File>,
}

impl SqliteStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(BloraError::storage)?;
            restrict_home(parent);
        }
        let conn = Connection::open(path).map_err(BloraError::storage)?;
        Self::from_connection(conn)
    }

    pub fn open_shared(path: impl AsRef<Path>, owner_lock_path: impl AsRef<Path>) -> Result<Self> {
        let owner_lock_path = owner_lock_path.as_ref();
        if let Some(parent) = owner_lock_path.parent() {
            std::fs::create_dir_all(parent).map_err(BloraError::storage)?;
            restrict_home(parent);
        }
        match std::fs::symlink_metadata(owner_lock_path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(BloraError::storage(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Runtime owner lock must be a regular non-symlink file",
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(BloraError::storage(error)),
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o700);
        }
        let owner_lock = options.open(owner_lock_path).map_err(BloraError::storage)?;
        restrict_home(owner_lock_path);
        use fs4::FileExt;
        FileExt::try_lock_shared(&owner_lock).map_err(|error| {
            let error: std::io::Error = error.into();
            BloraError::storage(error)
        })?;
        let mut store = Self::open(path)?;
        store._owner_lock = Some(owner_lock);
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(BloraError::storage)?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;",
        )
        .map_err(BloraError::storage)?;
        // Run the idempotent schema even when a migration version is already
        // recorded: local v14 introduced the request ledger, while the remote
        // schema used v14 for column additions and advanced through v19.
        conn.execute_batch(SCHEMA_SQL)
            .map_err(BloraError::storage)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (3, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        let _ = conn.execute("ALTER TABLE tasks ADD COLUMN cron TEXT", []);
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (4, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (5, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (6, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (7, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN user_id TEXT", []);
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (8, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        for statement in [
            "ALTER TABLE users ADD COLUMN passport_username TEXT",
            "ALTER TABLE users ADD COLUMN passport_nickname TEXT",
            "ALTER TABLE users ADD COLUMN passport_avatar TEXT",
            "ALTER TABLE users ADD COLUMN passport_email TEXT",
            "ALTER TABLE users ADD COLUMN passport_app_token TEXT",
            "ALTER TABLE users ADD COLUMN passport_refresh_token TEXT",
            "ALTER TABLE users ADD COLUMN passport_token_expires_at TEXT",
        ] {
            let _ = conn.execute(statement, []);
        }
        conn.execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_passport_username ON users(passport_username)",
            [],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (9, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (10, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (11, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (12, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        crate::search::ensure_index(&conn)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (13, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        let _ = conn.execute("ALTER TABLE sessions ADD COLUMN permission_mode TEXT", []);
        for statement in [
            "ALTER TABLE artifacts ADD COLUMN title TEXT",
            "ALTER TABLE artifacts ADD COLUMN mime TEXT",
            "ALTER TABLE artifacts ADD COLUMN size INTEGER",
            "ALTER TABLE artifacts ADD COLUMN sha256 TEXT",
            "ALTER TABLE artifacts ADD COLUMN updated_at TEXT",
            "ALTER TABLE artifacts ADD COLUMN deleted_at TEXT",
            "ALTER TABLE artifacts ADD COLUMN version INTEGER NOT NULL DEFAULT 1",
            "ALTER TABLE artifacts ADD COLUMN metadata TEXT",
        ] {
            let _ = conn.execute(statement, []);
        }
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (14, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (15, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (16, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (17, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        let _ = conn.execute(
            "ALTER TABLE agents ADD COLUMN summary_delivered INTEGER NOT NULL DEFAULT 0",
            [],
        );
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (18, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        let _ = conn.execute("ALTER TABLE team_tasks ADD COLUMN column_id TEXT", []);
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (19, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        let _ = conn.execute("ALTER TABLE agents ADD COLUMN owner_pid INTEGER", []);
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (20, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        let _ = conn.execute(
            "ALTER TABLE agents ADD COLUMN cancel_requested INTEGER NOT NULL DEFAULT 0",
            [],
        );
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (21, ?1)",
            params![now],
        )
        .map_err(BloraError::storage)?;
        Ok(Self {
            conn: Mutex::new(conn),
            clock: SystemClock,
            _owner_lock: None,
        })
    }

    /// Current storage schema version written by this build.
    pub const STORE_VERSION: u32 = 21;

    pub fn recover_interrupted_run_requests(&self) -> Result<usize> {
        let conn = self.lock();
        conn.execute(
            "UPDATE run_requests AS request
             SET status = COALESCE((
                 SELECT CASE event_type
                     WHEN 'run.completed' THEN 'succeeded'
                     WHEN 'run.failed' THEN 'failed'
                     WHEN 'run.cancelled' THEN 'cancelled'
                 END FROM events
                 WHERE session_id = request.session_id AND run_id = request.run_id
                   AND event_type IN ('run.completed', 'run.failed', 'run.cancelled')
                 ORDER BY sequence DESC LIMIT 1
             ), 'interrupted'), updated_at = ?1
             WHERE status = 'running'",
            params![Utc::now().to_rfc3339()],
        )
        .map_err(BloraError::storage)
    }

    pub fn reserve_run_request(
        &self,
        session_id: &SessionId,
        request_id: &str,
        prompt_hash: &str,
    ) -> Result<bool> {
        let conn = self.lock();
        let now = Utc::now();
        let cutoff = (now - chrono::Duration::hours(24)).to_rfc3339();
        conn.execute(
            "DELETE FROM run_requests WHERE status IN ('succeeded','failed','cancelled') AND updated_at < ?1",
            params![cutoff],
        )
        .map_err(BloraError::storage)?;
        let now = now.to_rfc3339();
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO run_requests (session_id, request_id, prompt_hash, status, accepted_at, updated_at) VALUES (?1, ?2, ?3, 'running', ?4, ?4)",
                params![session_id.as_str(), request_id, prompt_hash, now],
            )
            .map_err(BloraError::storage)?;
        Ok(inserted == 1)
    }

    pub fn list_run_requests(&self, session_id: &SessionId) -> Result<Vec<RunRequestRecord>> {
        let conn = self.lock();
        let mut statement = conn
            .prepare("SELECT request_id, prompt_hash, run_id, status, accepted_at, updated_at FROM run_requests WHERE session_id = ?1 ORDER BY accepted_at")
            .map_err(BloraError::storage)?;
        let rows = statement
            .query_map(params![session_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(BloraError::storage)?;
        let mut records = Vec::new();
        for row in rows {
            let (request_id, prompt_hash, run_id, status, accepted_at, updated_at) =
                row.map_err(BloraError::storage)?;
            records.push(RunRequestRecord {
                session_id: session_id.clone(),
                request_id,
                prompt_hash,
                run_id,
                status,
                accepted_at: DateTime::parse_from_rfc3339(&accepted_at)
                    .map_err(BloraError::storage)?
                    .with_timezone(&Utc),
                updated_at: DateTime::parse_from_rfc3339(&updated_at)
                    .map_err(BloraError::storage)?
                    .with_timezone(&Utc),
            });
        }
        Ok(records)
    }

    pub fn get_run_request(
        &self,
        session_id: &SessionId,
        request_id: &str,
    ) -> Result<Option<RunRequestRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT prompt_hash, run_id, status, accepted_at, updated_at FROM run_requests WHERE session_id = ?1 AND request_id = ?2",
                params![session_id.as_str(), request_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?)),
            )
            .optional()
            .map_err(BloraError::storage)?;
        row.map(|(prompt_hash, run_id, status, accepted_at, updated_at)| {
            Ok(RunRequestRecord {
                session_id: session_id.clone(),
                request_id: request_id.to_owned(),
                prompt_hash,
                run_id,
                status,
                accepted_at: DateTime::parse_from_rfc3339(&accepted_at)
                    .map_err(BloraError::storage)?
                    .with_timezone(&Utc),
                updated_at: DateTime::parse_from_rfc3339(&updated_at)
                    .map_err(BloraError::storage)?
                    .with_timezone(&Utc),
            })
        })
        .transpose()
    }

    pub fn finish_run_request(
        &self,
        session_id: &SessionId,
        request_id: &str,
        run_id: Option<&str>,
        status: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE run_requests SET run_id = COALESCE(?3, run_id), status = ?4, updated_at = ?5 WHERE session_id = ?1 AND request_id = ?2",
            params![session_id.as_str(), request_id, run_id, status, Utc::now().to_rfc3339()],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn queue_steer(&self, session_id: &SessionId, message: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO steers (session_id, message, created_at) VALUES (?1, ?2, ?3)",
            params![session_id.as_str(), message, Utc::now().to_rfc3339()],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    /// Pop every unconsumed steering message for the session, oldest first.
    pub fn take_steers(&self, session_id: &SessionId) -> Result<Vec<String>> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(BloraError::storage)?;
        let pending: Vec<(i64, String)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id, message FROM steers WHERE session_id = ?1 AND consumed_at IS NULL ORDER BY id ASC",
                )
                .map_err(BloraError::storage)?;
            let rows = stmt
                .query_map(params![session_id.as_str()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(BloraError::storage)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(BloraError::storage)?);
            }
            out
        };
        let now = Utc::now().to_rfc3339();
        for (id, _) in &pending {
            tx.execute(
                "UPDATE steers SET consumed_at = ?1 WHERE id = ?2",
                params![now, id],
            )
            .map_err(BloraError::storage)?;
        }
        tx.commit().map_err(BloraError::storage)?;
        Ok(pending.into_iter().map(|(_, message)| message).collect())
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn create_session(&self, spec: CreateSession) -> Result<SessionId> {
        let session_id = SessionId::generate();
        let now = self.clock.now();
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(BloraError::storage)?;
        tx.execute(
            "INSERT INTO sessions (id, title, workspace_path, mode, status, parent_session_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id.as_str(),
                spec.title,
                spec.workspace_path,
                spec.mode.as_str(),
                SessionStatus::Active.as_str(),
                spec.parent_session_id.as_ref().map(SessionId::as_str),
                now.to_rfc3339(),
                now.to_rfc3339(),
            ],
        )
        .map_err(BloraError::storage)?;

        let envelope = EventEnvelope::from_new(
            NewEvent::new(
                session_id.clone(),
                KnownPayload::SessionCreated(SessionCreated {
                    title: spec.title.clone(),
                    workspace_path: spec.workspace_path.clone(),
                    mode: spec.mode,
                    parent_session_id: spec.parent_session_id.clone(),
                }),
            ),
            1,
            &self.clock,
        )?;
        insert_event(&tx, &envelope)?;
        tx.execute(
            "INSERT INTO workspaces (path, last_session_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(path) DO UPDATE SET last_session_id = excluded.last_session_id, updated_at = excluded.updated_at",
            params![spec.workspace_path, session_id.as_str(), now.to_rfc3339()],
        )
        .map_err(BloraError::storage)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(session_id)
    }

    pub fn append(&self, new: NewEvent) -> Result<EventEnvelope> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(BloraError::storage)?;
        session_exists(&tx, &new.session_id)?;
        let next = next_sequence(&tx, &new.session_id)?;
        let envelope = EventEnvelope::from_new(new, next, &self.clock)?;
        envelope.validate()?;
        insert_event(&tx, &envelope)?;
        apply_denormalized(&tx, &envelope)?;
        crate::search::index_event(&tx, &envelope)?;
        tx.commit().map_err(BloraError::storage)?;
        Ok(envelope)
    }

    pub fn session_workspace_path(&self, session_id: &SessionId) -> Result<String> {
        self.lock()
            .query_row(
                "SELECT workspace_path FROM sessions WHERE id = ?1",
                params![session_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?
            .ok_or_else(|| BloraError::SessionNotFound(session_id.to_string()))
    }

    pub fn load_events(&self, session_id: &SessionId) -> Result<Vec<EventEnvelope>> {
        self.load_events_after(session_id, 0)
    }

    /// Events with `sequence > after`, in order. `after = 0` loads everything.
    pub fn load_events_after(
        &self,
        session_id: &SessionId,
        after: u64,
    ) -> Result<Vec<EventEnvelope>> {
        self.load_events_after_limit(session_id, after, usize::MAX)
    }

    pub fn load_events_after_limit(
        &self,
        session_id: &SessionId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<EventEnvelope>> {
        let Ok(after) = i64::try_from(after) else {
            return Ok(Vec::new());
        };
        let rows = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare_cached(
                    "SELECT event_id, schema_version, session_id, run_id, turn_id, parent_event_id,
                            causation_id, sequence, timestamp, actor, visibility, event_type, payload, metadata
                     FROM events WHERE session_id = ?1 AND sequence > ?2 ORDER BY sequence ASC LIMIT ?3",
                )
                .map_err(BloraError::storage)?;
            stmt.query_map(
                params![
                    session_id.as_str(),
                    after,
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                |row| {
                    Ok(EventRow {
                        event_id: row.get(0)?,
                        schema_version: row.get(1)?,
                        session_id: row.get(2)?,
                        run_id: row.get(3)?,
                        turn_id: row.get(4)?,
                        parent_event_id: row.get(5)?,
                        causation_id: row.get(6)?,
                        sequence: row.get(7)?,
                        timestamp: row.get(8)?,
                        actor: row.get(9)?,
                        visibility: row.get(10)?,
                        event_type: row.get(11)?,
                        payload: row.get(12)?,
                        metadata: row.get(13)?,
                    })
                },
            )
            .map_err(BloraError::storage)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(BloraError::storage)?
        };
        rows.into_iter().map(EventRow::into_envelope).collect()
    }

    pub fn load_projection(&self, session_id: &SessionId) -> Result<SessionProjection> {
        let events = self.load_events(session_id)?;
        if events.is_empty() {
            return Err(BloraError::SessionNotFound(session_id.to_string()));
        }
        rebuild(&events)
    }

    pub fn last_sequence(&self, session_id: &SessionId) -> Result<u64> {
        let conn = self.lock();
        let max: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE session_id = ?1",
                params![session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(BloraError::storage)?;
        Ok(u64::try_from(max).unwrap_or(0))
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT s.id,
                        COALESCE((SELECT json_extract(e.payload, '$.title') FROM events e
                                  WHERE e.session_id = s.id AND e.event_type = 'session.title.changed'
                                  ORDER BY e.sequence DESC LIMIT 1), s.title),
                        s.workspace_path, s.mode, s.status, s.updated_at,
                        COALESCE((SELECT MAX(sequence) FROM events e WHERE e.session_id = s.id), 0),
                        CASE
                            WHEN (SELECT latest.status FROM run_requests latest
                                  WHERE latest.session_id = s.id
                                  ORDER BY latest.accepted_at DESC, latest.request_id DESC LIMIT 1) = 'interrupted'
                              OR EXISTS (
                                  SELECT 1 FROM run_requests rr
                                  WHERE rr.session_id = s.id AND rr.status = 'interrupted'
                                    AND rr.run_id = (SELECT r.id FROM runs r WHERE r.session_id = s.id
                                                     ORDER BY r.created_at DESC, r.id DESC LIMIT 1)
                              ) THEN 'interrupted'
                            WHEN EXISTS (
                                SELECT 1 FROM events approval
                                WHERE approval.session_id = s.id
                                  AND approval.event_type = 'approval.requested'
                                  AND approval.run_id = (SELECT r.id FROM runs r WHERE r.session_id = s.id
                                                         ORDER BY r.created_at DESC, r.id DESC LIMIT 1)
                                  AND NOT EXISTS (
                                      SELECT 1 FROM events resolved
                                      WHERE resolved.session_id = s.id
                                        AND resolved.run_id = approval.run_id
                                        AND resolved.event_type = 'approval.resolved'
                                        AND resolved.sequence > approval.sequence
                                  )
                            ) THEN 'waiting_approval'
                            WHEN EXISTS (
                                SELECT 1 FROM events requested
                                WHERE requested.session_id = s.id
                                  AND requested.event_type = 'input.requested'
                                  AND requested.run_id = (SELECT r.id FROM runs r WHERE r.session_id = s.id
                                                          ORDER BY r.created_at DESC, r.id DESC LIMIT 1)
                                  AND NOT EXISTS (
                                      SELECT 1 FROM events provided
                                      WHERE provided.session_id = s.id
                                        AND provided.run_id = requested.run_id
                                        AND provided.event_type = 'input.provided'
                                        AND json_extract(provided.payload, '$.request_id') =
                                            json_extract(requested.payload, '$.request_id')
                                        AND provided.sequence > requested.sequence
                                  )
                            ) THEN 'waiting_input'
                            ELSE (SELECT r.status FROM runs r WHERE r.session_id = s.id
                                  ORDER BY r.created_at DESC, r.id DESC LIMIT 1)
                        END
                 FROM sessions s
                 ORDER BY s.updated_at DESC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            let (
                id,
                title,
                workspace_path,
                mode,
                status,
                updated_at,
                last_sequence,
                latest_run_status,
            ) = row.map_err(BloraError::storage)?;
            out.push(SessionSummary {
                id: SessionId::parse(&id)?,
                title,
                workspace_path,
                mode: Mode::parse(&mode)?,
                status: SessionStatus::parse(&status)?,
                updated_at: parse_time(&updated_at)?,
                last_sequence: u64::try_from(last_sequence).unwrap_or(0),
                latest_run_status,
            });
        }
        Ok(out)
    }

    pub fn session_parent(&self, session_id: &SessionId) -> Result<Option<SessionId>> {
        let conn = self.lock();
        let parent: Option<Option<String>> = conn
            .query_row(
                "SELECT parent_session_id FROM sessions WHERE id = ?1",
                params![session_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)?;
        match parent.flatten() {
            Some(id) => Ok(Some(SessionId::parse(&id)?)),
            None => Ok(None),
        }
    }

    pub fn insert_task(&self, id: &TaskId, spec: &CreateTask, now: DateTime<Utc>) -> Result<()> {
        let status = if spec.delay_until.is_some() {
            TaskStatus::Scheduled
        } else {
            TaskStatus::Queued
        };
        let conn = self.lock();
        conn.execute(
            "INSERT INTO tasks (
                id, session_id, title, prompt, status, run_id, delay_until,
                attempt, max_attempts, auto_approve, mock, cron, error, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, 0, ?7, ?8, ?9, ?10, NULL, ?11, ?12)",
            params![
                id.as_str(),
                spec.session_id.as_str(),
                spec.title,
                spec.prompt,
                status.as_str(),
                spec.delay_until.map(|t| t.to_rfc3339()),
                spec.max_attempts as i64,
                i64::from(spec.auto_approve),
                i64::from(spec.mock),
                spec.cron,
                now.to_rfc3339(),
                now.to_rfc3339(),
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn get_task(&self, task_id: &TaskId) -> Result<TaskRecord> {
        let conn = self.lock();
        let row = conn
            .query_row(
                "SELECT id, session_id, title, prompt, status, run_id, delay_until,
                        attempt, max_attempts, auto_approve, mock, error, created_at, updated_at, cron
                 FROM tasks WHERE id = ?1",
                params![task_id.as_str()],
                task_row,
            )
            .map_err(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => {
                    BloraError::Other(format!("task not found: {task_id}"))
                }
                other => BloraError::storage(other),
            })?;
        row_to_task(row)
    }

    pub fn list_tasks(&self, session_id: Option<&SessionId>) -> Result<Vec<TaskRecord>> {
        let conn = self.lock();
        let mut out = Vec::new();
        if let Some(session_id) = session_id {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, title, prompt, status, run_id, delay_until,
                            attempt, max_attempts, auto_approve, mock, error, created_at, updated_at, cron
                     FROM tasks WHERE session_id = ?1 ORDER BY created_at DESC",
                )
                .map_err(BloraError::storage)?;
            let rows = stmt
                .query_map(params![session_id.as_str()], task_row)
                .map_err(BloraError::storage)?;
            for row in rows {
                out.push(row_to_task(row.map_err(BloraError::storage)?)?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, title, prompt, status, run_id, delay_until,
                            attempt, max_attempts, auto_approve, mock, error, created_at, updated_at, cron
                     FROM tasks ORDER BY created_at DESC",
                )
                .map_err(BloraError::storage)?;
            let rows = stmt.query_map([], task_row).map_err(BloraError::storage)?;
            for row in rows {
                out.push(row_to_task(row.map_err(BloraError::storage)?)?);
            }
        }
        Ok(out)
    }

    pub fn claim_due_tasks(&self, now: DateTime<Utc>) -> Result<Vec<TaskRecord>> {
        let due = self.list_due(now)?;
        let mut claimed = Vec::new();
        for task in due {
            if self.cas_task_status(
                &task.id,
                &[TaskStatus::Queued, TaskStatus::Scheduled],
                TaskStatus::Running,
                now,
                None,
                None,
            )? {
                let mut running = self.get_task(&task.id)?;
                running.attempt += 1;
                self.set_task_attempt(&running.id, running.attempt, now)?;
                claimed.push(self.get_task(&task.id)?);
            }
        }
        Ok(claimed)
    }

    fn list_due(&self, now: DateTime<Utc>) -> Result<Vec<TaskRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, title, prompt, status, run_id, delay_until,
                        attempt, max_attempts, auto_approve, mock, error, created_at, updated_at, cron
                 FROM tasks
                 WHERE status IN ('queued', 'scheduled')
                   AND (delay_until IS NULL OR delay_until <= ?1)
                 ORDER BY created_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![now.to_rfc3339()], task_row)
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row_to_task(row.map_err(BloraError::storage)?)?);
        }
        Ok(out)
    }

    pub fn cas_task_status(
        &self,
        task_id: &TaskId,
        from: &[TaskStatus],
        to: TaskStatus,
        now: DateTime<Utc>,
        error: Option<&str>,
        run_id: Option<&RunId>,
    ) -> Result<bool> {
        let placeholders = from
            .iter()
            .map(|status| format!("'{}'", status.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "UPDATE tasks SET status = ?1, updated_at = ?2, error = ?3, run_id = COALESCE(?4, run_id)
             WHERE id = ?5 AND status IN ({placeholders})"
        );
        let conn = self.lock();
        let changed = conn
            .execute(
                &sql,
                params![
                    to.as_str(),
                    now.to_rfc3339(),
                    error,
                    run_id.map(RunId::as_str),
                    task_id.as_str(),
                ],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn set_task_attempt(
        &self,
        task_id: &TaskId,
        attempt: u32,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE tasks SET attempt = ?1, updated_at = ?2 WHERE id = ?3",
            params![attempt as i64, now.to_rfc3339(), task_id.as_str()],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn update_task_fields(
        &self,
        task_id: &TaskId,
        title: Option<&str>,
        prompt: Option<&str>,
        cron: Option<&str>,
        max_attempts: Option<u32>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE tasks SET
                    title = COALESCE(?2, title),
                    prompt = COALESCE(?3, prompt),
                    cron = COALESCE(?4, cron),
                    max_attempts = COALESCE(?5, max_attempts),
                    updated_at = ?6
                 WHERE id = ?1 AND status NOT IN ('running')",
                params![
                    task_id.as_str(),
                    title,
                    prompt,
                    cron,
                    max_attempts.map(i64::from),
                    now.to_rfc3339()
                ],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn delete_task(&self, task_id: &TaskId) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "DELETE FROM tasks WHERE id = ?1 AND status NOT IN ('running')",
                params![task_id.as_str()],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn run_task_now(&self, task_id: &TaskId, now: DateTime<Utc>) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE tasks SET status = 'queued', delay_until = ?2, attempt = 0, error = NULL,
                    updated_at = ?2
                 WHERE id = ?1 AND status NOT IN ('running')",
                params![task_id.as_str(), now.to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn reschedule_task(
        &self,
        task_id: &TaskId,
        delay_until: DateTime<Utc>,
        now: DateTime<Utc>,
        error: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE tasks SET status = 'scheduled', delay_until = ?1, updated_at = ?2, error = ?3
             WHERE id = ?4",
            params![
                delay_until.to_rfc3339(),
                now.to_rfc3339(),
                error,
                task_id.as_str()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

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
        let seq = next_sequence(&tx, &session)?;
        let envelope = EventEnvelope::from_new(NewEvent::new(session, payload), seq, &self.clock)?;
        envelope.validate()?;
        insert_event(&tx, &envelope)?;
        apply_denormalized(&tx, &envelope)?;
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

    pub fn archive_session(&self, session_id: &SessionId, now: DateTime<Utc>) -> Result<()> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE sessions SET status = 'archived', updated_at = ?1 WHERE id = ?2",
                params![now.to_rfc3339(), session_id.as_str()],
            )
            .map_err(BloraError::storage)?;
        if changed == 0 {
            return Err(BloraError::SessionNotFound(session_id.to_string()));
        }
        Ok(())
    }

    pub fn upsert_memory(
        &self,
        workspace_path: &str,
        key: &str,
        value: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO memories (workspace_path, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(workspace_path, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![workspace_path, key, value, now.to_rfc3339()],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_memories(&self, workspace_path: &str) -> Result<Vec<MemoryRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT workspace_path, key, value, updated_at FROM memories
                 WHERE workspace_path = ?1 ORDER BY key ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![workspace_path], |row| {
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
            let (workspace_path, key, value, updated_at) = row.map_err(BloraError::storage)?;
            out.push(MemoryRecord {
                workspace_path,
                key,
                value,
                updated_at: parse_time(&updated_at)?,
            });
        }
        Ok(out)
    }

    pub fn get_memory(&self, workspace_path: &str, key: &str) -> Result<Option<MemoryRecord>> {
        Ok(self
            .list_memories(workspace_path)?
            .into_iter()
            .find(|item| item.key == key))
    }

    pub fn delete_memory(&self, workspace_path: &str, key: &str) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "DELETE FROM memories WHERE workspace_path = ?1 AND key = ?2",
                params![workspace_path, key],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn set_session_setting(
        &self,
        session_id: &SessionId,
        key: &str,
        value: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO session_settings (session_id, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![session_id.as_str(), key, value, Utc::now().to_rfc3339()],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn get_session_setting(&self, session_id: &SessionId, key: &str) -> Result<Option<String>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT value FROM session_settings WHERE session_id = ?1 AND key = ?2",
            params![session_id.as_str(), key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(BloraError::storage)
    }

    pub fn enable_session_tool(
        &self,
        session_id: &SessionId,
        tool_name: &str,
        source: &str,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO session_tools (session_id, tool_name, source, discovered_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id, tool_name) DO UPDATE SET
                 source = excluded.source,
                 discovered_at = excluded.discovered_at",
            params![
                session_id.as_str(),
                tool_name,
                source,
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_session_tools(&self, session_id: &SessionId) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT tool_name FROM session_tools WHERE session_id = ?1 ORDER BY discovered_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![session_id.as_str()], |row| row.get::<_, String>(0))
            .map_err(BloraError::storage)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(BloraError::storage)
    }

    pub fn insert_attachment(
        &self,
        session_id: &SessionId,
        run_id: Option<&RunId>,
        attachment: &AttachmentRef,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR REPLACE INTO attachments
             (id, session_id, run_id, kind, mime, size, sha256, path, name, width, height, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                attachment.id,
                session_id.as_str(),
                run_id.map(RunId::as_str),
                attachment.kind,
                attachment.mime,
                i64::try_from(attachment.bytes).unwrap_or(i64::MAX),
                attachment.sha256,
                attachment.path,
                attachment.name,
                attachment.width.map(i64::from),
                attachment.height.map(i64::from),
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn get_attachment(&self, id: &str) -> Result<Option<AttachmentRef>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, kind, mime, name, path, sha256, size, width, height
             FROM attachments WHERE id = ?1",
            params![id],
            |row| {
                Ok(AttachmentRef {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    mime: row.get(2)?,
                    name: row.get(3)?,
                    path: row.get(4)?,
                    sha256: row.get(5)?,
                    bytes: row.get::<_, i64>(6)? as u64,
                    width: row.get::<_, Option<i64>>(7)?.map(|value| value as u32),
                    height: row.get::<_, Option<i64>>(8)?.map(|value| value as u32),
                })
            },
        )
        .optional()
        .map_err(BloraError::storage)
    }

    pub fn usage_totals(&self, session_id: Option<&SessionId>) -> Result<UsageTotals> {
        let conn = self.lock();
        let (input, output, cached): (i64, i64, i64) = if let Some(session_id) = session_id {
            conn.query_row(
                "SELECT COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cached_tokens),0)
                 FROM provider_usage WHERE session_id = ?1",
                params![session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(BloraError::storage)?
        } else {
            conn.query_row(
                "SELECT COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cached_tokens),0)
                 FROM provider_usage",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(BloraError::storage)?
        };
        Ok(UsageTotals {
            input_tokens: u64::try_from(input).unwrap_or(0),
            output_tokens: u64::try_from(output).unwrap_or(0),
            cached_tokens: u64::try_from(cached).unwrap_or(0),
        })
    }

    /// Daily usage joined to run models, plus every session’s lifetime.
    pub fn usage_activity(&self) -> Result<UsageActivity> {
        self.usage_activity_for_user(None, 100_000)
    }

    pub fn usage_activity_for_user(
        &self,
        user_id: Option<&str>,
        limit: usize,
    ) -> Result<UsageActivity> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT substr(u.created_at, 1, 10),
                        COALESCE(r.model, ''),
                        u.session_id,
                        SUM(u.input_tokens),
                        SUM(u.output_tokens),
                        SUM(u.cached_tokens)
                 FROM provider_usage u
                 JOIN sessions s ON s.id = u.session_id
                 LEFT JOIN runs r ON r.id = u.run_id
                 WHERE (?1 IS NULL OR s.user_id = ?1)
                 GROUP BY 1, 2, 3
                 ORDER BY 1, 2, 3
                 LIMIT ?2",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![user_id, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )
            .map_err(BloraError::storage)?;
        let mut samples = Vec::new();
        for row in rows {
            let (day, model, session_id, input, output, cached) =
                row.map_err(BloraError::storage)?;
            let Some(day) = NaiveDate::parse_from_str(&day, "%Y-%m-%d").ok() else {
                continue;
            };
            samples.push(UsageSample {
                day,
                model,
                session_id,
                input_tokens: u64::try_from(input).unwrap_or(0),
                output_tokens: u64::try_from(output).unwrap_or(0),
                cached_tokens: u64::try_from(cached).unwrap_or(0),
            });
        }
        drop(stmt);
        let mut stmt = conn
            .prepare(
                "SELECT id, created_at, updated_at FROM sessions
                 WHERE (?1 IS NULL OR user_id = ?1)
                 ORDER BY created_at LIMIT ?2",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![user_id, i64::try_from(limit).unwrap_or(i64::MAX)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .map_err(BloraError::storage)?;
        let mut sessions = Vec::new();
        for row in rows {
            let (id, created_at, updated_at) = row.map_err(BloraError::storage)?;
            sessions.push(SessionSpan {
                id,
                created_at: parse_time(&created_at)?,
                updated_at: parse_time(&updated_at)?,
            });
        }
        Ok(UsageActivity { samples, sessions })
    }

    pub fn insert_artifact(
        &self,
        id: &blora_types::ArtifactId,
        session_id: &SessionId,
        kind: &str,
        path: Option<&str>,
        content: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO artifacts (id, session_id, kind, path, content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id.as_str(),
                session_id.as_str(),
                kind,
                path,
                content,
                now.to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_artifacts(&self, session_id: Option<&SessionId>) -> Result<Vec<ArtifactRecord>> {
        let conn = self.lock();
        let mut out = Vec::new();
        if let Some(session_id) = session_id {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, kind, path, content, title, mime, size, sha256,
                            COALESCE(updated_at, created_at), deleted_at,
                            COALESCE(version, 1), metadata, created_at
                     FROM artifacts
                     WHERE session_id = ?1 AND deleted_at IS NULL ORDER BY created_at DESC",
                )
                .map_err(BloraError::storage)?;
            let rows = stmt
                .query_map(params![session_id.as_str()], artifact_row)
                .map_err(BloraError::storage)?;
            for row in rows {
                out.push(row_to_artifact(row.map_err(BloraError::storage)?)?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id, session_id, kind, path, content, title, mime, size, sha256,
                            COALESCE(updated_at, created_at), deleted_at,
                            COALESCE(version, 1), metadata, created_at
                     FROM artifacts WHERE deleted_at IS NULL ORDER BY created_at DESC",
                )
                .map_err(BloraError::storage)?;
            let rows = stmt
                .query_map([], artifact_row)
                .map_err(BloraError::storage)?;
            for row in rows {
                out.push(row_to_artifact(row.map_err(BloraError::storage)?)?);
            }
        }
        Ok(out)
    }

    pub fn get_artifact(&self, id: &ArtifactId) -> Result<Option<ArtifactRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, session_id, kind, path, content, title, mime, size, sha256,
                    COALESCE(updated_at, created_at), deleted_at,
                    COALESCE(version, 1), metadata, created_at
             FROM artifacts WHERE id = ?1",
            params![id.as_str()],
            artifact_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(row_to_artifact)
        .transpose()
    }

    pub fn insert_artifact_record(&self, record: &ArtifactRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR REPLACE INTO artifacts
             (id, session_id, kind, path, content, title, mime, size, sha256,
              updated_at, deleted_at, version, metadata, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                record.id.as_str(),
                record.session_id.as_str(),
                record.kind,
                record.path,
                record.content,
                record.title,
                record.mime,
                record.size.and_then(|value| i64::try_from(value).ok()),
                record.sha256,
                record.updated_at.to_rfc3339(),
                record.deleted_at.map(|value| value.to_rfc3339()),
                i64::from(record.version),
                record.metadata,
                record.created_at.to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn update_artifact(
        &self,
        id: &ArtifactId,
        title: Option<&str>,
        content: Option<&str>,
        path: Option<&str>,
        mime: Option<&str>,
        size: Option<u64>,
        sha256: Option<&str>,
        metadata: Option<&str>,
    ) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE artifacts SET
                    title = COALESCE(?2, title),
                    content = COALESCE(?3, content),
                    path = COALESCE(?4, path),
                    mime = COALESCE(?5, mime),
                    size = COALESCE(?6, size),
                    sha256 = COALESCE(?7, sha256),
                    metadata = COALESCE(?8, metadata),
                    updated_at = ?9,
                    version = COALESCE(version, 1) + 1
                 WHERE id = ?1 AND deleted_at IS NULL",
                params![
                    id.as_str(),
                    title,
                    content,
                    path,
                    mime,
                    size.and_then(|value| i64::try_from(value).ok()),
                    sha256,
                    metadata,
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn delete_artifact(&self, id: &ArtifactId) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE artifacts SET deleted_at = ?2, updated_at = ?2
                 WHERE id = ?1 AND deleted_at IS NULL",
                params![id.as_str(), Utc::now().to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn insert_goal(&self, goal: &GoalRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR REPLACE INTO goals
             (id, session_id, parent_goal_id, title, description, status, priority, progress,
              due_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                goal.id.as_str(),
                goal.session_id.as_str(),
                goal.parent_goal_id
                    .as_ref()
                    .map(blora_types::GoalId::as_str),
                goal.title,
                goal.description,
                goal.status,
                goal.priority,
                goal.progress,
                goal.due_at.map(|time| time.to_rfc3339()),
                goal.created_at.to_rfc3339(),
                goal.updated_at.to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn get_goal(&self, id: &blora_types::GoalId) -> Result<Option<GoalRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, session_id, parent_goal_id, title, description, status, priority,
                    progress, due_at, created_at, updated_at FROM goals WHERE id = ?1",
            params![id.as_str()],
            goal_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(row_to_goal)
        .transpose()
    }

    pub fn list_goals(&self, session_id: &SessionId) -> Result<Vec<GoalRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, parent_goal_id, title, description, status, priority,
                        progress, due_at, created_at, updated_at
                 FROM goals WHERE session_id = ?1 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![session_id.as_str()], goal_row)
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row_to_goal(row.map_err(BloraError::storage)?)?);
        }
        Ok(out)
    }

    pub fn update_goal(
        &self,
        id: &blora_types::GoalId,
        title: Option<&str>,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<i64>,
        progress: Option<i64>,
        due_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute(
                "UPDATE goals SET
                    title = COALESCE(?2, title),
                    description = COALESCE(?3, description),
                    status = COALESCE(?4, status),
                    priority = COALESCE(?5, priority),
                    progress = COALESCE(?6, progress),
                    due_at = COALESCE(?7, due_at),
                    updated_at = ?8
                 WHERE id = ?1",
                params![
                    id.as_str(),
                    title,
                    description,
                    status,
                    priority,
                    progress,
                    due_at.map(|time| time.to_rfc3339()),
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn delete_goal(&self, id: &blora_types::GoalId) -> Result<bool> {
        let conn = self.lock();
        let changed = conn
            .execute("DELETE FROM goals WHERE id = ?1", params![id.as_str()])
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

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
            .query_map(params![workspace_path], team_row)
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row_to_team(row.map_err(BloraError::storage)?)?);
        }
        Ok(out)
    }

    pub fn get_team(&self, id: &blora_types::TeamId) -> Result<Option<TeamRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, workspace_path, name, description, created_at, updated_at
             FROM teams WHERE id = ?1",
            params![id.as_str()],
            team_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(row_to_team)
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
            .query_map(params![team_id.as_str()], team_task_row)
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row_to_team_task(row.map_err(BloraError::storage)?)?);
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
            team_task_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(row_to_team_task)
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

    pub fn insert_workflow(&self, workflow: &WorkflowRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO workflows (id, session_id, name, definition_json, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                workflow.id.as_str(),
                workflow.session_id.as_str(),
                workflow.name,
                workflow.definition_json,
                workflow.status,
                workflow.created_at.to_rfc3339(),
                workflow.updated_at.to_rfc3339()
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn list_workflows(&self, session_id: &SessionId) -> Result<Vec<WorkflowRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, name, definition_json, status, created_at, updated_at
                 FROM workflows WHERE session_id = ?1 ORDER BY created_at DESC",
            )
            .map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(params![session_id.as_str()], workflow_row)
            .map_err(BloraError::storage)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row_to_workflow(row.map_err(BloraError::storage)?)?);
        }
        Ok(out)
    }

    pub fn get_workflow(&self, id: &blora_types::WorkflowId) -> Result<Option<WorkflowRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, session_id, name, definition_json, status, created_at, updated_at
             FROM workflows WHERE id = ?1",
            params![id.as_str()],
            workflow_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(row_to_workflow)
        .transpose()
    }

    pub fn delete_workflow(&self, id: &blora_types::WorkflowId) -> Result<bool> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM workflow_runs WHERE workflow_id = ?1",
            params![id.as_str()],
        )
        .map_err(BloraError::storage)?;
        let changed = conn
            .execute("DELETE FROM workflows WHERE id = ?1", params![id.as_str()])
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
    }

    pub fn insert_workflow_run(&self, run: &WorkflowRunRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO workflow_runs
             (id, workflow_id, status, current_step, state_json, started_at, finished_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                run.id.as_str(),
                run.workflow_id.as_str(),
                run.status,
                run.current_step,
                run.state_json,
                run.started_at.to_rfc3339(),
                run.finished_at.map(|time| time.to_rfc3339())
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    pub fn get_workflow_run(
        &self,
        id: &blora_types::WorkflowRunId,
    ) -> Result<Option<WorkflowRunRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, workflow_id, status, current_step, state_json, started_at, finished_at
             FROM workflow_runs WHERE id = ?1",
            params![id.as_str()],
            workflow_run_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(row_to_workflow_run)
        .transpose()
    }

    pub fn latest_workflow_run(
        &self,
        workflow_id: &blora_types::WorkflowId,
    ) -> Result<Option<WorkflowRunRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, workflow_id, status, current_step, state_json, started_at, finished_at
             FROM workflow_runs WHERE workflow_id = ?1 ORDER BY started_at DESC LIMIT 1",
            params![workflow_id.as_str()],
            workflow_run_row,
        )
        .optional()
        .map_err(BloraError::storage)?
        .map(row_to_workflow_run)
        .transpose()
    }

    pub fn update_workflow_run(
        &self,
        id: &blora_types::WorkflowRunId,
        status: &str,
        current_step: i64,
        state_json: &str,
        finished: bool,
    ) -> Result<bool> {
        let conn = self.lock();
        let now = Utc::now().to_rfc3339();
        let changed = conn
            .execute(
                "UPDATE workflow_runs SET status = ?2, current_step = ?3, state_json = ?4,
                    finished_at = ?5 WHERE id = ?1",
                params![
                    id.as_str(),
                    status,
                    current_step,
                    state_json,
                    finished.then(|| now.clone())
                ],
            )
            .map_err(BloraError::storage)?;
        Ok(changed > 0)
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

type TaskRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i64,
    i64,
    Option<String>,
    String,
    String,
    Option<String>,
);

fn task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
    ))
}

fn row_to_task(row: TaskRow) -> Result<TaskRecord> {
    let (
        id,
        session_id,
        title,
        prompt,
        status,
        run_id,
        delay_until,
        attempt,
        max_attempts,
        auto_approve,
        mock,
        error,
        created_at,
        updated_at,
        cron,
    ) = row;
    Ok(TaskRecord {
        id: TaskId::parse(&id)?,
        session_id: SessionId::parse(&session_id)?,
        title,
        prompt,
        status: TaskStatus::parse(&status)?,
        run_id: run_id.as_deref().map(RunId::parse).transpose()?,
        delay_until: delay_until.as_deref().map(parse_time).transpose()?,
        attempt: u32::try_from(attempt).unwrap_or(0),
        max_attempts: u32::try_from(max_attempts).unwrap_or(3),
        auto_approve: auto_approve != 0,
        mock: mock != 0,
        cron: cron.filter(|value| !value.is_empty()),
        error,
        created_at: parse_time(&created_at)?,
        updated_at: parse_time(&updated_at)?,
    })
}

struct EventRow {
    event_id: String,
    schema_version: i64,
    session_id: String,
    run_id: Option<String>,
    turn_id: Option<String>,
    parent_event_id: Option<String>,
    causation_id: Option<String>,
    sequence: i64,
    timestamp: String,
    actor: String,
    visibility: String,
    event_type: String,
    payload: String,
    metadata: String,
}

impl EventRow {
    fn into_envelope(self) -> Result<EventEnvelope> {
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

fn insert_event(tx: &rusqlite::Transaction<'_>, event: &EventEnvelope) -> Result<()> {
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

fn next_sequence(tx: &rusqlite::Transaction<'_>, session_id: &SessionId) -> Result<u64> {
    let max: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE session_id = ?1",
            params![session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(BloraError::storage)?;
    Ok(u64::try_from(max).unwrap_or(0) + 1)
}

fn session_exists(tx: &rusqlite::Transaction<'_>, session_id: &SessionId) -> Result<()> {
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

fn apply_denormalized(tx: &rusqlite::Transaction<'_>, event: &EventEnvelope) -> Result<()> {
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

fn status_from_payload(payload: &KnownPayload) -> Option<&'static str> {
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

fn restrict_home(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(path) {
            let mut perms = metadata.permissions();
            perms.set_mode(0o700);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    let _ = path;
}

type GoalRow = (
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    String,
    i64,
    i64,
    Option<String>,
    String,
    String,
);

fn goal_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GoalRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
    ))
}

fn row_to_goal(row: GoalRow) -> Result<GoalRecord> {
    let (
        id,
        session_id,
        parent_goal_id,
        title,
        description,
        status,
        priority,
        progress,
        due_at,
        created_at,
        updated_at,
    ) = row;
    Ok(GoalRecord {
        id: blora_types::GoalId::parse(&id)?,
        session_id: SessionId::parse(&session_id)?,
        parent_goal_id: parent_goal_id
            .map(|value| blora_types::GoalId::parse(&value))
            .transpose()?,
        title,
        description,
        status,
        priority,
        progress,
        due_at: due_at.map(|value| parse_time(&value)).transpose()?,
        created_at: parse_time(&created_at)?,
        updated_at: parse_time(&updated_at)?,
    })
}

type TeamRow = (String, String, String, Option<String>, String, String);

fn team_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

fn row_to_team(row: TeamRow) -> Result<TeamRecord> {
    let (id, workspace_path, name, description, created_at, updated_at) = row;
    Ok(TeamRecord {
        id: blora_types::TeamId::parse(&id)?,
        workspace_path,
        name,
        description,
        created_at: parse_time(&created_at)?,
        updated_at: parse_time(&updated_at)?,
    })
}

type TeamTaskRow = (
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    String,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
    Option<String>,
);

fn team_task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TeamTaskRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
    ))
}

fn row_to_team_task(row: TeamTaskRow) -> Result<TeamTaskRecord> {
    let (
        id,
        team_id,
        column_id,
        title,
        description,
        status,
        priority,
        assignee_agent_id,
        depends_on_json,
        blocked_reason,
        review_state,
        heartbeat_at,
        created_at,
        updated_at,
        completed_at,
    ) = row;
    Ok(TeamTaskRecord {
        id: blora_types::TeamTaskId::parse(&id)?,
        team_id: blora_types::TeamId::parse(&team_id)?,
        column_id,
        title,
        description,
        status,
        priority,
        assignee_agent_id: assignee_agent_id
            .map(|value| AgentId::parse(&value))
            .transpose()?,
        depends_on_json,
        blocked_reason,
        review_state,
        heartbeat_at: heartbeat_at.map(|value| parse_time(&value)).transpose()?,
        created_at: parse_time(&created_at)?,
        updated_at: parse_time(&updated_at)?,
        completed_at: completed_at.map(|value| parse_time(&value)).transpose()?,
    })
}

type WorkflowRow = (String, String, String, String, String, String, String);

fn workflow_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn row_to_workflow(row: WorkflowRow) -> Result<WorkflowRecord> {
    let (id, session_id, name, definition_json, status, created_at, updated_at) = row;
    Ok(WorkflowRecord {
        id: blora_types::WorkflowId::parse(&id)?,
        session_id: SessionId::parse(&session_id)?,
        name,
        definition_json,
        status,
        created_at: parse_time(&created_at)?,
        updated_at: parse_time(&updated_at)?,
    })
}

type WorkflowRunRow = (String, String, String, i64, String, String, Option<String>);

fn workflow_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowRunRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn row_to_workflow_run(row: WorkflowRunRow) -> Result<WorkflowRunRecord> {
    let (id, workflow_id, status, current_step, state_json, started_at, finished_at) = row;
    Ok(WorkflowRunRecord {
        id: blora_types::WorkflowRunId::parse(&id)?,
        workflow_id: blora_types::WorkflowId::parse(&workflow_id)?,
        status,
        current_step,
        state_json,
        started_at: parse_time(&started_at)?,
        finished_at: finished_at.map(|value| parse_time(&value)).transpose()?,
    })
}

type ArtifactRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    String,
    Option<String>,
    i64,
    Option<String>,
    String,
);

fn artifact_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArtifactRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
    ))
}

fn row_to_artifact(row: ArtifactRow) -> Result<ArtifactRecord> {
    let (
        id,
        session_id,
        kind,
        path,
        content,
        title,
        mime,
        size,
        sha256,
        updated_at,
        deleted_at,
        version,
        metadata,
        created_at,
    ) = row;
    Ok(ArtifactRecord {
        id: ArtifactId::parse(&id)?,
        session_id: SessionId::parse(&session_id)?,
        kind,
        path,
        content,
        title,
        mime,
        size: size.and_then(|value| u64::try_from(value).ok()),
        sha256,
        updated_at: parse_time(&updated_at)?,
        deleted_at: deleted_at.map(|value| parse_time(&value)).transpose()?,
        version: u32::try_from(version).unwrap_or(1),
        metadata,
        created_at: parse_time(&created_at)?,
    })
}

fn parse_time(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(BloraError::storage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_events::UserInput;
    use blora_session::TranscriptItem;

    #[test]
    fn file_store_uses_wal_and_full_synchronous_durability() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(dir.path().join("state.sqlite")).unwrap();
        let connection = store.conn.lock().unwrap();
        let journal_mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        let synchronous: i64 = connection
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        assert_eq!(synchronous, 2, "FULL synchronous mode is required");
    }

    #[cfg(unix)]
    #[test]
    fn shared_runtime_store_rejects_symlinked_owner_lock() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.lock");
        std::fs::write(&target, "do not lock target").unwrap();
        let lock_path = dir.path().join("daemon.lock");
        symlink(&target, &lock_path).unwrap();
        let result = SqliteStore::open_shared(dir.path().join("state.sqlite"), &lock_path);
        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(target).unwrap(),
            "do not lock target"
        );
    }

    #[cfg(unix)]
    #[test]
    fn shared_runtime_store_blocks_exclusive_daemon_lock_until_drop() {
        use fs4::FileExt;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.sqlite");
        let lock_path = dir.path().join("daemon.lock");
        let store = SqliteStore::open_shared(&db, &lock_path).unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        assert!(matches!(
            FileExt::try_lock(&file),
            Err(fs4::TryLockError::WouldBlock)
        ));
        drop(store);
        assert!(FileExt::try_lock(&file).is_ok());
    }

    #[test]
    fn agent_cancel_request_is_persisted_and_terminal_update_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("agents.sqlite");
        let parent_store = SqliteStore::open(&db).unwrap();
        let parent = parent_store
            .create_session(CreateSession {
                title: Some("parent".to_owned()),
                workspace_path: dir.path().display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let child = parent_store
            .create_session(CreateSession {
                title: Some("child".to_owned()),
                workspace_path: dir.path().display().to_string(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let now = Utc::now();
        let record = AgentRecord {
            id: AgentId::generate(),
            parent_session_id: parent.clone(),
            child_session_id: child,
            role: "worker".to_owned(),
            depth: 1,
            status: "running".to_owned(),
            budget_turns: 6,
            summary: None,
            summary_delivered: false,
            owner_pid: Some(std::process::id()),
            cancel_requested: false,
            created_at: now,
            updated_at: now,
        };
        assert!(parent_store.try_insert_running_agent(&record, 1).unwrap());
        let other = SqliteStore::open(&db).unwrap();
        assert!(other.request_agent_cancel(&record.id).unwrap());
        assert!(parent_store.agent_cancel_requested(&record.id).unwrap());
        assert_eq!(other.list_cancel_requested_agents().unwrap().len(), 1);
        assert!(
            parent_store
                .finish_agent_if_running(&record.id, "cancelled", Some("cancelled"), Utc::now())
                .unwrap()
        );
        assert!(!other.request_agent_cancel(&record.id).unwrap());
        assert!(!parent_store.agent_cancel_requested(&record.id).unwrap());
        assert!(
            !parent_store
                .try_insert_running_agent(
                    &AgentRecord {
                        id: AgentId::generate(),
                        child_session_id: record.child_session_id.clone(),
                        ..record.clone()
                    },
                    0
                )
                .unwrap()
        );
    }

    #[test]
    fn resume_agent_if_terminal_updates_owner_atomically_and_only_once() {
        let store = SqliteStore::open_in_memory().unwrap();
        let parent = store
            .create_session(CreateSession {
                title: Some("parent".to_owned()),
                workspace_path: ".".to_owned(),
                mode: Mode::Agent,
                parent_session_id: None,
            })
            .unwrap();
        let child = store
            .create_session(CreateSession {
                title: Some("child".to_owned()),
                workspace_path: ".".to_owned(),
                mode: Mode::Code,
                parent_session_id: Some(parent.clone()),
            })
            .unwrap();
        let now = Utc::now();
        let id = AgentId::generate();
        store
            .insert_agent(&AgentRecord {
                id: id.clone(),
                parent_session_id: parent,
                child_session_id: child,
                role: "worker".to_owned(),
                depth: 1,
                status: "completed".to_owned(),
                budget_turns: 6,
                summary: Some("old summary".to_owned()),
                summary_delivered: true,
                owner_pid: None,
                cancel_requested: true,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        assert!(
            store
                .resume_agent_if_terminal(&id, 4242, Utc::now())
                .unwrap()
        );
        let running = store.get_agent(&id).unwrap();
        assert_eq!(running.status, "running");
        assert_eq!(running.summary, None);
        assert_eq!(running.owner_pid, Some(4242));
        assert!(!running.cancel_requested);
        assert!(
            !store
                .resume_agent_if_terminal(&id, 4343, Utc::now())
                .unwrap()
        );
        assert_eq!(store.get_agent(&id).unwrap().owner_pid, Some(4242));
    }

    #[test]
    fn session_list_uses_latest_title_event_even_with_stale_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let id = {
            let store = SqliteStore::open(&path).unwrap();
            let id = store
                .create_session(CreateSession {
                    title: Some("tui".to_owned()),
                    workspace_path: "/tmp/ws".to_owned(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            for title in ["自动标题", "手动标题"] {
                store
                    .append(NewEvent::new(
                        id.clone(),
                        KnownPayload::SessionTitleChanged(blora_events::SessionTitleChanged {
                            title: title.to_owned(),
                            generated: title == "自动标题",
                        }),
                    ))
                    .unwrap();
            }
            let saved: String = store
                .lock()
                .query_row(
                    "SELECT title FROM sessions WHERE id = ?1",
                    params![id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(saved, "手动标题");
            // Simulate metadata left stale by an older build.
            store
                .lock()
                .execute(
                    "UPDATE sessions SET title = 'tui' WHERE id = ?1",
                    params![id.as_str()],
                )
                .unwrap();
            id
        };
        let store = SqliteStore::open(&path).unwrap();
        let summary = store.list_sessions().unwrap().remove(0);
        assert_eq!(summary.title.as_deref(), Some("手动标题"));
        assert_eq!(summary.latest_run_status, None);
        assert_eq!(
            store
                .load_projection(&id)
                .unwrap()
                .session
                .unwrap()
                .title
                .as_deref(),
            Some("手动标题")
        );
    }

    #[test]
    fn session_summaries_include_latest_run_and_interrupted_ledger_status() {
        use blora_events::{RunCreated, RunStarted};
        use blora_types::{RunId, TurnId, Visibility};

        let store = SqliteStore::open_in_memory().unwrap();
        let session_id = store
            .create_session(CreateSession {
                title: Some("run-status".to_owned()),
                workspace_path: "/tmp/run-status".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let run_id = RunId::generate();
        store
            .append(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::RunCreated(RunCreated {
                        mode: Mode::Code,
                        model: None,
                        permission_mode: None,
                    }),
                )
                .with_run(run_id.clone())
                .with_turn(TurnId::generate()),
            )
            .unwrap();
        let last_sequence = store.last_sequence(&session_id).unwrap();
        store
            .append(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::RunStarted(RunStarted { model: None }),
                )
                .with_run(run_id.clone())
                .with_turn(TurnId::generate())
                .with_visibility(Visibility::User),
            )
            .unwrap();
        assert_eq!(last_sequence + 1, store.last_sequence(&session_id).unwrap());
        assert_eq!(
            store.list_sessions().unwrap()[0]
                .latest_run_status
                .as_deref(),
            Some("running")
        );
        store
            .append(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::InputRequested(blora_events::InputRequested {
                        request_id: "ask-run-status".to_owned(),
                        question: "Continue?".to_owned(),
                        options: Vec::new(),
                        call_id: None,
                        questions: Vec::new(),
                    }),
                )
                .with_run(run_id.clone())
                .with_turn(TurnId::generate()),
            )
            .unwrap();
        assert_eq!(
            store.list_sessions().unwrap()[0]
                .latest_run_status
                .as_deref(),
            Some("waiting_input")
        );
        let approval_id = blora_types::ApprovalId::generate();
        store
            .append(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::ApprovalRequested(blora_events::ApprovalRequested {
                        approval_id: approval_id.clone(),
                        capability: "file.write".to_owned(),
                        summary: "write a file".to_owned(),
                        policy_version: 1,
                    }),
                )
                .with_run(run_id.clone())
                .with_turn(TurnId::generate()),
            )
            .unwrap();
        assert_eq!(
            store.list_sessions().unwrap()[0]
                .latest_run_status
                .as_deref(),
            Some("waiting_approval")
        );
        store
            .append(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::ApprovalResolved(blora_events::ApprovalResolved {
                        approval_id,
                        decision: "allow".to_owned(),
                    }),
                )
                .with_run(run_id.clone())
                .with_turn(TurnId::generate()),
            )
            .unwrap();
        assert_eq!(
            store.list_sessions().unwrap()[0]
                .latest_run_status
                .as_deref(),
            Some("waiting_input")
        );
        store
            .append(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::InputProvided(blora_events::InputProvided {
                        request_id: "ask-run-status".to_owned(),
                        answer: Some("yes".to_owned()),
                    }),
                )
                .with_run(run_id.clone())
                .with_turn(TurnId::generate()),
            )
            .unwrap();
        assert_eq!(
            store.list_sessions().unwrap()[0]
                .latest_run_status
                .as_deref(),
            Some("running")
        );
        store
            .reserve_run_request(&session_id, "unassociated-interrupted", "hash")
            .unwrap();
        store
            .finish_run_request(&session_id, "unassociated-interrupted", None, "interrupted")
            .unwrap();
        assert_eq!(
            store.list_sessions().unwrap()[0]
                .latest_run_status
                .as_deref(),
            Some("interrupted")
        );
    }

    #[test]
    fn usage_activity_filters_owner_and_enforces_query_limit_in_sql() {
        use blora_events::{RunCreated, UsageRecorded};
        use blora_types::RunId;

        let store = SqliteStore::open_in_memory().unwrap();
        let owner = store.create_user("usage owner").unwrap().0;
        let other = store.create_user("usage other").unwrap().0;
        let make_session = |title: &str, owner_id: &str| {
            let session = store
                .create_session(CreateSession {
                    title: Some(title.to_owned()),
                    workspace_path: format!("/tmp/{title}"),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            store.set_session_user(&session, owner_id).unwrap();
            let run = RunId::generate();
            store
                .append(
                    NewEvent::new(
                        session.clone(),
                        KnownPayload::RunCreated(RunCreated {
                            mode: Mode::Code,
                            model: Some(title.to_owned()),
                            permission_mode: None,
                        }),
                    )
                    .with_run(run.clone()),
                )
                .unwrap();
            store
                .append(
                    NewEvent::new(
                        session.clone(),
                        KnownPayload::UsageRecorded(UsageRecorded {
                            input_tokens: 3,
                            output_tokens: 2,
                            cached_tokens: 1,
                        }),
                    )
                    .with_run(run),
                )
                .unwrap();
            session
        };
        let visible = make_session("visible-usage", &owner.id);
        let _hidden = make_session("hidden-usage", &other.id);
        let activity = store.usage_activity_for_user(Some(&owner.id), 10).unwrap();
        assert_eq!(activity.samples.len(), 1);
        assert_eq!(activity.samples[0].session_id, visible.to_string());
        assert_eq!(activity.sessions.len(), 1);
        assert_eq!(activity.sessions[0].id, visible.to_string());
        let limited = store.usage_activity_for_user(Some(&owner.id), 0).unwrap();
        assert!(limited.samples.is_empty());
        assert!(limited.sessions.is_empty());
    }

    #[test]
    fn opens_local_v14_database_without_losing_run_requests() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let id = SessionId::generate();
        {
            let conn = Connection::open(&path).unwrap();
            // Local v14 had the ledger, but not the remote permission column.
            conn.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
                 INSERT INTO schema_migrations VALUES (14, '2026-01-01T00:00:00+00:00');
                 CREATE TABLE sessions (
                    id TEXT PRIMARY KEY, title TEXT, workspace_path TEXT NOT NULL,
                    mode TEXT NOT NULL, status TEXT NOT NULL, parent_session_id TEXT,
                    user_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
                 );
                 CREATE TABLE run_requests (
                    session_id TEXT NOT NULL REFERENCES sessions(id), request_id TEXT NOT NULL,
                    prompt_hash TEXT NOT NULL, run_id TEXT, status TEXT NOT NULL,
                    accepted_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                    PRIMARY KEY (session_id, request_id)
                 );",
            )
            .unwrap();
            let stamp = "2026-01-01T00:00:00+00:00";
            conn.execute(
                "INSERT INTO sessions VALUES (?1, NULL, '/v14/workspace', 'code', 'active', NULL, NULL, ?2, ?2)",
                params![id.as_str(), stamp],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO run_requests VALUES (?1, 'old-request', 'hash', NULL, 'running', ?2, ?2)",
                params![id.as_str(), stamp],
            )
            .unwrap();
        }

        let store = SqliteStore::open(&path).unwrap();
        let conn = store.lock();
        let (v14_stamp, latest_version) = conn
            .query_row(
                "SELECT applied_at, (SELECT MAX(version) FROM schema_migrations)
                 FROM schema_migrations WHERE version = 14",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?)),
            )
            .unwrap();
        assert_eq!(v14_stamp, "2026-01-01T00:00:00+00:00");
        assert_eq!(latest_version, SqliteStore::STORE_VERSION);
        let permission: Option<String> = conn
            .query_row("SELECT permission_mode FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(permission, None);
        drop(conn);

        assert_eq!(store.session_workspace_path(&id).unwrap(), "/v14/workspace");
        assert!(
            !store
                .reserve_run_request(&id, "old-request", "hash")
                .unwrap()
        );
        assert_eq!(store.recover_interrupted_run_requests().unwrap(), 1);
        assert_eq!(
            store.list_run_requests(&id).unwrap()[0].status,
            "interrupted"
        );
    }

    #[test]
    fn recovery_reconciles_only_terminal_events_linked_to_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("state.sqlite");
        let store = SqliteStore::open(&database).unwrap();
        let session = store
            .create_session(CreateSession {
                title: None,
                workspace_path: dir.path().display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        for (key, payload) in [
            ("succeeded", KnownPayload::RunCompleted(Default::default())),
            (
                "failed",
                KnownPayload::RunFailed(blora_events::RunFailed {
                    error: "test".into(),
                }),
            ),
            ("cancelled", KnownPayload::RunCancelled(Default::default())),
        ] {
            let run = RunId::generate();
            store.reserve_run_request(&session, key, "hash").unwrap();
            store
                .finish_run_request(&session, key, Some(run.as_str()), "running")
                .unwrap();
            store
                .append(NewEvent::new(session.clone(), payload).with_run(run))
                .unwrap();
        }
        store
            .reserve_run_request(&session, "unlinked", "hash")
            .unwrap();
        drop(store);

        let reopened = SqliteStore::open(&database).unwrap();
        assert_eq!(reopened.recover_interrupted_run_requests().unwrap(), 4);
        for request in reopened.list_run_requests(&session).unwrap() {
            if request.request_id == "unlinked" {
                assert_eq!(request.status, "interrupted");
                assert!(request.run_id.is_none());
            } else {
                assert_eq!(request.status, request.request_id);
                assert!(request.run_id.is_some());
            }
        }
        assert_eq!(reopened.recover_interrupted_run_requests().unwrap(), 0);
    }

    #[test]
    fn run_request_ledger_survives_restart_and_marks_running_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let session_id = {
            let store = SqliteStore::open(&path).unwrap();
            let session_id = store
                .create_session(CreateSession {
                    title: Some("ledger".to_owned()),
                    workspace_path: dir.path().display().to_string(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            assert!(
                store
                    .reserve_run_request(&session_id, "request-a", "hash-a")
                    .unwrap()
            );
            assert!(
                !store
                    .reserve_run_request(&session_id, "request-a", "hash-a")
                    .unwrap()
            );
            store
                .finish_run_request(&session_id, "request-a", Some("run_test"), "succeeded")
                .unwrap();
            assert!(
                store
                    .reserve_run_request(&session_id, "request-b", "hash-b")
                    .unwrap()
            );
            session_id
        };
        let reopened = SqliteStore::open(&path).unwrap();
        assert_eq!(reopened.recover_interrupted_run_requests().unwrap(), 1);
        let completed = reopened
            .get_run_request(&session_id, "request-a")
            .unwrap()
            .unwrap();
        assert_eq!(completed.status, "succeeded");
        assert_eq!(completed.run_id.as_deref(), Some("run_test"));
        reopened
            .lock()
            .execute(
                "UPDATE run_requests SET updated_at = ?1 WHERE session_id = ?2 AND request_id = ?3",
                params![
                    (Utc::now() - chrono::Duration::hours(25)).to_rfc3339(),
                    session_id.as_str(),
                    "request-a"
                ],
            )
            .unwrap();
        assert!(
            reopened
                .reserve_run_request(&session_id, "request-a", "hash-a")
                .unwrap()
        );
        assert_eq!(
            reopened
                .get_run_request(&session_id, "request-b")
                .unwrap()
                .unwrap()
                .status,
            "interrupted"
        );
    }

    #[test]
    fn persist_reopen_and_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = SqliteStore::open(&path).unwrap();
            let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let session_id = {
            let store = SqliteStore::open(&path).unwrap();
            let session_id = store
                .create_session(CreateSession {
                    title: Some("one".to_owned()),
                    workspace_path: "/tmp/ws".to_owned(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            store
                .append(NewEvent::new(
                    session_id.clone(),
                    KnownPayload::UserInput(UserInput {
                        text: "hello".to_owned(),
                        ..Default::default()
                    }),
                ))
                .unwrap();
            session_id
        };

        let reopened = SqliteStore::open(&path).unwrap();
        let projection = reopened.load_projection(&session_id).unwrap();
        assert_eq!(projection.last_sequence, 2);
        assert!(matches!(
            projection.transcript[0],
            TranscriptItem::User { .. }
        ));
    }

    #[test]
    fn events_are_append_only() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .create_session(CreateSession {
                title: None,
                workspace_path: "/tmp/ws".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let conn = store.lock();
        let err = conn
            .execute("UPDATE events SET event_type = 'x' WHERE sequence = 1", [])
            .unwrap_err();
        assert!(err.to_string().contains("append-only"));
    }

    #[test]
    fn usage_activity_groups_days_and_models() {
        use blora_events::{RunCreated, UsageRecorded};
        use blora_types::RunId;

        let store = SqliteStore::open_in_memory().unwrap();
        let session = store
            .create_session(CreateSession {
                title: Some("stats".to_owned()),
                workspace_path: "/tmp/ws".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let fable = RunId::generate();
        let opus = RunId::generate();
        store
            .append(
                NewEvent::new(
                    session.clone(),
                    KnownPayload::RunCreated(RunCreated {
                        mode: Mode::Code,
                        model: Some("Fable 5.1".to_owned()),
                        permission_mode: None,
                    }),
                )
                .with_run(fable.clone()),
            )
            .unwrap();
        store
            .append(
                NewEvent::new(
                    session.clone(),
                    KnownPayload::UsageRecorded(UsageRecorded {
                        input_tokens: 100,
                        output_tokens: 40,
                        cached_tokens: 7,
                    }),
                )
                .with_run(fable),
            )
            .unwrap();
        store
            .append(
                NewEvent::new(
                    session.clone(),
                    KnownPayload::RunCreated(RunCreated {
                        mode: Mode::Code,
                        model: Some("Opus 5.5".to_owned()),
                        permission_mode: None,
                    }),
                )
                .with_run(opus.clone()),
            )
            .unwrap();
        store
            .append(
                NewEvent::new(
                    session.clone(),
                    KnownPayload::UsageRecorded(UsageRecorded {
                        input_tokens: 5,
                        output_tokens: 2,
                        cached_tokens: 0,
                    }),
                )
                .with_run(opus),
            )
            .unwrap();
        store
            .lock()
            .execute(
                "UPDATE provider_usage SET created_at = '2026-09-14T01:00:00+00:00' WHERE input_tokens = 100",
                [],
            )
            .unwrap();
        store
            .lock()
            .execute(
                "UPDATE provider_usage SET created_at = '2026-09-16T01:00:00+00:00' WHERE input_tokens = 5",
                [],
            )
            .unwrap();
        store
            .lock()
            .execute(
                "UPDATE sessions SET created_at = '2026-09-14T00:00:00+00:00', updated_at = '2026-09-16T00:00:00+00:00' WHERE id = ?1",
                params![session.as_str()],
            )
            .unwrap();

        let activity = store.usage_activity().unwrap();
        assert_eq!(activity.samples.len(), 2);
        assert_eq!(activity.samples[0].model, "Fable 5.1");
        assert_eq!(activity.samples[0].day.to_string(), "2026-09-14");
        assert_eq!(activity.samples[0].cached_tokens, 7);
        assert_eq!(activity.samples[1].model, "Opus 5.5");
        assert_eq!(activity.samples[1].output_tokens, 2);
        assert_eq!(activity.sessions.len(), 1);
        assert_eq!(
            activity.sessions[0].created_at.date_naive().to_string(),
            "2026-09-14"
        );
    }

    #[test]
    fn artifact_crud_and_soft_delete() {
        let store = SqliteStore::open_in_memory().unwrap();
        let session = store
            .create_session(CreateSession {
                title: Some("artifacts".to_owned()),
                workspace_path: "/tmp/ws".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let id = ArtifactId::generate();
        let now = Utc::now();
        store
            .insert_artifact_record(&ArtifactRecord {
                id: id.clone(),
                session_id: session.clone(),
                kind: "markdown".to_owned(),
                path: Some(".blora/artifacts/s/a.md".to_owned()),
                content: Some("# A".to_owned()),
                title: Some("A".to_owned()),
                mime: Some("text/markdown".to_owned()),
                size: Some(3),
                sha256: None,
                updated_at: now,
                deleted_at: None,
                version: 1,
                metadata: None,
                created_at: now,
            })
            .unwrap();
        let record = store.get_artifact(&id).unwrap().unwrap();
        assert_eq!(record.title.as_deref(), Some("A"));
        assert!(
            store
                .update_artifact(&id, Some("B"), Some("# B"), None, None, Some(3), None, None)
                .unwrap()
        );
        let record = store.get_artifact(&id).unwrap().unwrap();
        assert_eq!(record.version, 2);
        assert_eq!(record.content.as_deref(), Some("# B"));
        assert!(store.delete_artifact(&id).unwrap());
        assert!(
            store
                .get_artifact(&id)
                .unwrap()
                .unwrap()
                .deleted_at
                .is_some()
        );
        assert!(store.list_artifacts(Some(&session)).unwrap().is_empty());
    }
}
