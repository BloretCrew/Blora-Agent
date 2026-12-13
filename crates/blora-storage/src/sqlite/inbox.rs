// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, serde::Serialize)]
pub struct InboxItem {
    pub id: i64,
    pub mode: String,
    pub text: String,
    pub attachments: Value,
    pub client_message_id: String,
    pub status: String,
}

fn read_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<InboxItem> {
    let attachments = serde_json::from_str(&row.get::<_, String>(3)?).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(err))
    })?;
    Ok(InboxItem {
        id: row.get(0)?,
        mode: row.get(1)?,
        text: row.get(2)?,
        attachments,
        client_message_id: row.get(4)?,
        status: row.get(5)?,
    })
}

impl SqliteStore {
    /// A nonempty key identifies one submission for the entire lifetime of the session.
    pub fn inbox_push(
        &self,
        session: &SessionId,
        mode: &str,
        text: &str,
        attachments: &Value,
        key: &str,
    ) -> Result<InboxItem> {
        if !matches!(mode, "steer" | "follow_up") {
            return Err(BloraError::storage("invalid inbox mode"));
        }
        // Compare retries to the original submission, not the edited/promoted item.
        let hash = if key.is_empty() {
            None
        } else {
            let bytes =
                serde_json::to_vec(&(mode, text, attachments)).map_err(BloraError::storage)?;
            Some(format!("{:x}", Sha256::digest(bytes)))
        };
        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(BloraError::storage)?;
        event_store::session_exists(&tx, session)?;
        let inserted = tx.execute(
            "INSERT INTO steers (session_id, mode, message, attachments, client_message_id, created_at, submission_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id, client_message_id) WHERE client_message_id <> '' DO NOTHING",
            params![session.as_str(), mode, text, attachments.to_string(), key, self.clock.now().to_rfc3339(), hash],
        ).map_err(BloraError::storage)?;
        let item = if inserted == 1 {
            InboxItem {
                id: tx.last_insert_rowid(),
                mode: mode.into(),
                text: text.into(),
                attachments: attachments.clone(),
                client_message_id: key.into(),
                status: "pending".into(),
            }
        } else {
            let (item, original) = tx.query_row(
                "SELECT id, mode, message, attachments, client_message_id, status, submission_hash FROM steers
                 WHERE session_id=?1 AND client_message_id=?2 AND client_message_id <> ''",
                params![session.as_str(), key], |row| Ok((read_item(row)?,row.get::<_,Option<String>>(6)?)),
            ).map_err(BloraError::storage)?;
            if hash != original {
                return Err(BloraError::storage("inbox client_message_id conflict"));
            }
            item
        };
        tx.commit().map_err(BloraError::storage)?;
        Ok(item)
    }

    pub fn inbox_list(&self, session: &SessionId) -> Result<Vec<InboxItem>> {
        let conn = self.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT id, mode, message, attachments, client_message_id, status FROM steers
             WHERE session_id=?1 AND consumed_at IS NULL AND status IN ('pending','claimed') ORDER BY id",
        ).map_err(BloraError::storage)?;
        stmt.query_map([session.as_str()], read_item)
            .map_err(BloraError::storage)?
            .collect::<rusqlite::Result<_>>()
            .map_err(BloraError::storage)
    }

    pub fn inbox_paused(&self, session: &SessionId) -> Result<bool> {
        Ok(self
            .get_session_setting(session, "inbox.paused")?
            .as_deref()
            == Some("true"))
    }

    pub fn inbox_update(
        &self,
        session: &SessionId,
        id: i64,
        action: &str,
        text: Option<&str>,
    ) -> Result<bool> {
        if matches!(action, "pause" | "resume") {
            self.set_session_setting(
                session,
                "inbox.paused",
                if action == "pause" { "true" } else { "false" },
            )?;
            return Ok(true);
        }
        let conn = self.lock();
        let sid = session.as_str();
        let changed = match action {
            "edit" => conn.execute(
                "UPDATE steers SET message=?3 WHERE session_id=?1 AND id=?2 AND status='pending'",
                params![sid, id, text.ok_or_else(|| BloraError::storage("missing inbox text"))?],
            ),
            "cancel" => conn.execute(
                "UPDATE steers SET status='cancelled', consumed_at=?3 WHERE session_id=?1 AND id=?2 AND status='pending'",
                params![sid, id, self.clock.now().to_rfc3339()],
            ),
            "clear" if id == 0 => conn.execute(
                "UPDATE steers SET status='cancelled', consumed_at=?2 WHERE session_id=?1 AND status='pending'",
                params![sid, self.clock.now().to_rfc3339()],
            ),
            "promote" => conn.execute(
                "UPDATE steers SET mode='steer' WHERE session_id=?1 AND id=?2 AND status='pending' AND mode='follow_up'",
                params![sid, id],
            ),
            "claim" => conn.execute(
                "UPDATE steers SET status='claimed', owner_pid=?3 WHERE session_id=?1 AND id=?2 AND status='pending' AND consumed_at IS NULL
                 AND NOT EXISTS (SELECT 1 FROM session_settings WHERE session_id=?1 AND key='inbox.paused' AND value='true')",
                params![sid, id, std::process::id()],
            ),
            "release" => conn.execute(
                "UPDATE steers SET status='pending', owner_pid=NULL WHERE session_id=?1 AND id=?2 AND status='claimed' AND owner_pid=?3",
                params![sid, id, std::process::id()],
            ),
            "deliver" => return deliver(&conn, session, id),
            "fail" => conn.execute(
                "UPDATE steers SET status='failed', consumed_at=?3 WHERE session_id=?1 AND id=?2 AND status='claimed' AND owner_pid=?4",
                params![sid, id, self.clock.now().to_rfc3339(), std::process::id()],
            ),
            _ => return Err(BloraError::storage("invalid inbox action or id")),
        }.map_err(BloraError::storage)?;
        Ok(changed > 0)
    }
}

fn deliver(conn: &Connection, session: &SessionId, id: i64) -> Result<bool> {
    conn.execute(
        "UPDATE steers SET status='delivered', consumed_at=?3 WHERE session_id=?1 AND id=?2 AND status='claimed' AND owner_pid=?4",
        params![session.as_str(), id, Utc::now().to_rfc3339(), std::process::id()],
    ).map(|changed| changed == 1).map_err(BloraError::storage)
}

pub(super) fn acknowledge_input(
    tx: &rusqlite::Transaction<'_>,
    event: &EventEnvelope,
) -> Result<()> {
    if event.event_type == "user.input"
        && let Some(value) = event
            .metadata
            .get("inbox_id")
            .or_else(|| event.payload.get("inbox_id"))
    {
        let id = value
            .as_i64()
            .ok_or_else(|| BloraError::storage("invalid inbox_id"))?;
        if !deliver(tx, &event.session_id, id)? {
            return Err(BloraError::storage(
                "inbox item is not claimed by this session",
            ));
        }
    }
    Ok(())
}

// Only a positive indication of a dead owner permits redelivery. In particular,
// permission failures and missing process inspection utilities are not death.
fn owner_gone(pid: u32) -> bool {
    if pid == std::process::id() || pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .env("LC_ALL", "C")
            .args(["-0", &pid.to_string()])
            .output()
            .is_ok_and(|output| {
                !output.status.success()
                    && String::from_utf8_lossy(&output.stderr).contains("No such process")
            })
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && !output.stdout.is_empty()
                    && !output.stdout.contains(&b'"')
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

pub(super) fn recover_abandoned(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let mut stmt = tx.prepare("SELECT DISTINCT owner_pid FROM steers WHERE status='claimed' AND consumed_at IS NULL AND owner_pid IS NOT NULL").map_err(BloraError::storage)?;
    let owners = stmt
        .query_map([], |row| row.get::<_, u32>(0))
        .map_err(BloraError::storage)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(BloraError::storage)?;
    for pid in owners.into_iter().filter(|pid| owner_gone(*pid)) {
        tx.execute("UPDATE steers SET status='pending', owner_pid=NULL WHERE status='claimed' AND owner_pid=?1", [pid]).map_err(BloraError::storage)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
