// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;
use chrono::Utc;

fn parse_row_time(index: usize, value: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                index,
                rusqlite::types::Type::Text,
                Box::new(err),
            )
        })
}

fn decode_message_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GroupMessageRecord> {
    let mentions_json: String = row.get(10)?;
    let attachments: String = row.get(12)?;
    let mentioned_bot: i64 = row.get(13)?;
    let consumed_at: Option<String> = row.get(14)?;
    Ok(GroupMessageRecord {
        seq: row.get(0)?,
        id: row.get(1)?,
        channel_id: row.get(2)?,
        group_id: row.get(3)?,
        message_id: row.get(4)?,
        timestamp: parse_row_time(5, &row.get::<_, String>(5)?)?,
        sender_id: row.get(6)?,
        sender_name: row.get(7)?,
        sender_role: row.get(8)?,
        content: row.get(9)?,
        mentions: serde_json::from_str(&mentions_json).unwrap_or_default(),
        reply_to_message_id: row.get(11)?,
        attachments,
        mentioned_bot: mentioned_bot != 0,
        consumed_at: consumed_at
            .as_deref()
            .map(|value| parse_row_time(14, value))
            .transpose()?,
        created_at: parse_row_time(15, &row.get::<_, String>(15)?)?,
    })
}

fn decode_wake_log_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GroupWakeLogRecord> {
    Ok(GroupWakeLogRecord {
        seq: row.get(0)?,
        id: row.get(1)?,
        channel_id: row.get(2)?,
        group_id: row.get(3)?,
        timestamp: parse_row_time(4, &row.get::<_, String>(4)?)?,
        trigger: row.get(5)?,
        decision: row.get(6)?,
        reason: row.get(7)?,
        run_id: row.get(8)?,
        details: row.get(9)?,
    })
}

const MESSAGE_COLUMNS: &str = "seq, id, channel_id, group_id, message_id, timestamp, \
    sender_id, sender_name, sender_role, content, mentions, reply_to_message_id, \
    attachments, mentioned_bot, consumed_at, created_at";

const WAKE_LOG_COLUMNS: &str =
    "seq, id, channel_id, group_id, timestamp, trigger, decision, reason, run_id, details";

impl SqliteStore {
    /// Insert a group message; returns `false` when `(channel_id, message_id)` already exists.
    pub fn insert_group_message(&self, record: &GroupMessageRecord) -> Result<bool> {
        let conn = self.lock();
        let mentions = serde_json::to_string(&record.mentions).map_err(BloraError::storage)?;
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO group_messages (
                    id, channel_id, group_id, message_id, timestamp, sender_id, sender_name,
                    sender_role, content, mentions, reply_to_message_id, attachments,
                    mentioned_bot, consumed_at, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    record.id,
                    record.channel_id,
                    record.group_id,
                    record.message_id,
                    record.timestamp.to_rfc3339(),
                    record.sender_id,
                    record.sender_name,
                    record.sender_role,
                    record.content,
                    mentions,
                    record.reply_to_message_id,
                    record.attachments,
                    i64::from(record.mentioned_bot),
                    record.consumed_at.map(|dt| dt.to_rfc3339()),
                    record.created_at.to_rfc3339(),
                ],
            )
            .map_err(BloraError::storage)?;
        Ok(inserted > 0)
    }

    /// Return the most recent `limit` messages for a group in ascending order.
    pub fn list_group_messages(
        &self,
        channel_id: &str,
        group_id: &str,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM (
                SELECT {MESSAGE_COLUMNS} FROM group_messages
                WHERE channel_id = ?1 AND group_id = ?2
                ORDER BY seq DESC LIMIT ?3
             ) ORDER BY seq ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![channel_id, group_id, limit as i64],
                decode_message_row,
            )
            .map_err(BloraError::storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(BloraError::storage)
    }

    /// Return messages with `seq > after_seq` in ascending order (incremental polling).
    pub fn list_group_messages_after(
        &self,
        channel_id: &str,
        group_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM group_messages
             WHERE channel_id = ?1 AND group_id = ?2 AND seq > ?3
             ORDER BY seq ASC LIMIT ?4"
        );
        let mut stmt = conn.prepare(&sql).map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![channel_id, group_id, after_seq, limit as i64],
                decode_message_row,
            )
            .map_err(BloraError::storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(BloraError::storage)
    }

    /// Return up to `limit` messages older than `before_seq` in ascending order.
    pub fn list_group_messages_before(
        &self,
        channel_id: &str,
        group_id: &str,
        before_seq: i64,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM (
                SELECT {MESSAGE_COLUMNS} FROM group_messages
                WHERE channel_id = ?1 AND group_id = ?2 AND seq < ?3
                ORDER BY seq DESC LIMIT ?4
             ) ORDER BY seq ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![channel_id, group_id, before_seq, limit as i64],
                decode_message_row,
            )
            .map_err(BloraError::storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(BloraError::storage)
    }

    pub fn unseen_group_messages(
        &self,
        channel_id: &str,
        group_id: &str,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM group_messages
             WHERE channel_id = ?1 AND group_id = ?2 AND consumed_at IS NULL
             ORDER BY seq ASC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![channel_id, group_id, limit as i64],
                decode_message_row,
            )
            .map_err(BloraError::storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(BloraError::storage)
    }

    pub fn mark_group_messages_consumed(
        &self,
        channel_id: &str,
        group_id: &str,
        up_to_seq: i64,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        let conn = self.lock();
        let updated = conn
            .execute(
                "UPDATE group_messages SET consumed_at = ?1
                 WHERE channel_id = ?2 AND group_id = ?3 AND consumed_at IS NULL AND seq <= ?4",
                params![now.to_rfc3339(), channel_id, group_id, up_to_seq],
            )
            .map_err(BloraError::storage)?;
        Ok(updated)
    }

    /// Delete messages older than `cutoff` and keep at most `max_messages` newest per group.
    pub fn prune_group_messages(
        &self,
        channel_id: &str,
        group_id: &str,
        cutoff: DateTime<Utc>,
        max_messages: usize,
    ) -> Result<usize> {
        let conn = self.lock();
        let mut deleted = conn
            .execute(
                "DELETE FROM group_messages
                 WHERE channel_id = ?1 AND group_id = ?2 AND timestamp < ?3",
                params![channel_id, group_id, cutoff.to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
        if max_messages > 0 {
            let offset = i64::try_from(max_messages).unwrap_or(i64::MAX);
            deleted += conn
                .execute(
                    "DELETE FROM group_messages
                     WHERE channel_id = ?1 AND group_id = ?2 AND seq <= (
                        SELECT seq FROM group_messages
                        WHERE channel_id = ?1 AND group_id = ?2
                        ORDER BY seq DESC LIMIT 1 OFFSET ?3
                     )",
                    params![channel_id, group_id, offset],
                )
                .map_err(BloraError::storage)?;
        }
        Ok(deleted)
    }

    /// Apply retention to every group; `max_messages == 0` disables the per-group cap.
    pub fn prune_all_group_messages(
        &self,
        retention_days: u32,
        max_messages: u32,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        let cutoff = now - chrono::Duration::days(i64::from(retention_days.max(1)));
        let groups: Vec<(String, String)> = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare("SELECT DISTINCT channel_id, group_id FROM group_messages")
                .map_err(BloraError::storage)?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(BloraError::storage)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(BloraError::storage)?
        };
        let mut deleted = 0;
        for (channel_id, group_id) in groups {
            deleted +=
                self.prune_group_messages(&channel_id, &group_id, cutoff, max_messages as usize)?;
        }
        Ok(deleted)
    }

    pub fn clear_group_timeline(&self, channel_id: &str, group_id: &str) -> Result<usize> {
        let conn = self.lock();
        let deleted = conn
            .execute(
                "DELETE FROM group_messages WHERE channel_id = ?1 AND group_id = ?2",
                params![channel_id, group_id],
            )
            .map_err(BloraError::storage)?;
        Ok(deleted)
    }

    pub fn insert_group_wake_log(&self, record: &GroupWakeLogRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO group_wake_logs (
                id, channel_id, group_id, timestamp, trigger, decision, reason, run_id, details
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                record.id,
                record.channel_id,
                record.group_id,
                record.timestamp.to_rfc3339(),
                record.trigger,
                record.decision,
                record.reason,
                record.run_id,
                record.details,
            ],
        )
        .map_err(BloraError::storage)?;
        Ok(())
    }

    /// Return wake logs newest first, optionally filtered by channel/group.
    pub fn list_group_wake_logs(
        &self,
        channel_id: Option<&str>,
        group_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<GroupWakeLogRecord>> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {WAKE_LOG_COLUMNS} FROM group_wake_logs
             WHERE (?1 IS NULL OR channel_id = ?1) AND (?2 IS NULL OR group_id = ?2)
             ORDER BY seq DESC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(BloraError::storage)?;
        let rows = stmt
            .query_map(
                params![channel_id, group_id, limit as i64],
                decode_wake_log_row,
            )
            .map_err(BloraError::storage)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(BloraError::storage)
    }

    pub fn prune_group_wake_logs(&self, retention_days: u32, now: DateTime<Utc>) -> Result<usize> {
        let cutoff = now - chrono::Duration::days(i64::from(retention_days.max(1)));
        let conn = self.lock();
        let deleted = conn
            .execute(
                "DELETE FROM group_wake_logs WHERE timestamp < ?1",
                params![cutoff.to_rfc3339()],
            )
            .map_err(BloraError::storage)?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(seq_hint: u64, message_id: &str, ts: &str) -> GroupMessageRecord {
        let ts = DateTime::parse_from_rfc3339(ts)
            .unwrap()
            .with_timezone(&Utc);
        GroupMessageRecord {
            seq: 0,
            id: format!("m-{message_id}-{seq_hint}"),
            channel_id: "qq-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: message_id.to_owned(),
            timestamp: ts,
            sender_id: "u1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: None,
            content: format!("hello {message_id}"),
            mentions: vec![],
            reply_to_message_id: None,
            attachments: "[]".to_owned(),
            mentioned_bot: false,
            consumed_at: None,
            created_at: ts,
        }
    }

    #[test]
    fn timeline_insert_dedupes_and_tracks_unseen() {
        let store = SqliteStore::open_in_memory().unwrap();
        let a = msg(1, "m1", "2026-12-28T00:00:01Z");
        assert!(store.insert_group_message(&a).unwrap());
        assert!(!store.insert_group_message(&a).unwrap());
        store
            .insert_group_message(&msg(2, "m2", "2026-12-28T00:00:02Z"))
            .unwrap();

        let all = store.list_group_messages("qq-main", "G1", 10).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].message_id, "m1");
        let unseen = store.unseen_group_messages("qq-main", "G1", 10).unwrap();
        assert_eq!(unseen.len(), 2);
        let consumed = store
            .mark_group_messages_consumed("qq-main", "G1", unseen[0].seq, Utc::now())
            .unwrap();
        assert_eq!(consumed, 1);
        let unseen = store.unseen_group_messages("qq-main", "G1", 10).unwrap();
        assert_eq!(unseen.len(), 1);
        assert_eq!(unseen[0].message_id, "m2");

        let after = store
            .list_group_messages_after("qq-main", "G1", all[0].seq, 10)
            .unwrap();
        assert_eq!(after.len(), 1);
        let before = store
            .list_group_messages_before("qq-main", "G1", all[1].seq, 10)
            .unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].message_id, "m1");
    }

    #[test]
    fn timeline_prunes_by_age_and_cap_and_clears() {
        let store = SqliteStore::open_in_memory().unwrap();
        for i in 0..5 {
            let ts = format!("2026-12-28T00:00:0{i}Z");
            store
                .insert_group_message(&msg(i, &format!("m{i}"), &ts))
                .unwrap();
        }
        let cutoff = DateTime::parse_from_rfc3339("2026-12-28T00:00:03Z")
            .unwrap()
            .with_timezone(&Utc);
        let deleted = store
            .prune_group_messages("qq-main", "G1", cutoff, 2)
            .unwrap();
        assert_eq!(deleted, 3);
        let left = store.list_group_messages("qq-main", "G1", 10).unwrap();
        assert_eq!(left.len(), 2);
        assert_eq!(left[0].message_id, "m3");
        assert_eq!(left[1].message_id, "m4");

        assert_eq!(store.clear_group_timeline("qq-main", "G1").unwrap(), 2);
        assert!(
            store
                .list_group_messages("qq-main", "G1", 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn wake_logs_are_listed_newest_first_and_pruned() {
        let store = SqliteStore::open_in_memory().unwrap();
        for (i, ts) in ["2026-12-20T00:00:00Z", "2026-12-28T00:00:00Z"]
            .iter()
            .enumerate()
        {
            let ts = DateTime::parse_from_rfc3339(ts)
                .unwrap()
                .with_timezone(&Utc);
            store
                .insert_group_wake_log(&GroupWakeLogRecord {
                    seq: 0,
                    id: format!("w{i}"),
                    channel_id: "qq-main".to_owned(),
                    group_id: "G1".to_owned(),
                    timestamp: ts,
                    trigger: "keyword".to_owned(),
                    decision: "wake".to_owned(),
                    reason: "matched".to_owned(),
                    run_id: None,
                    details: "{}".to_owned(),
                })
                .unwrap();
        }
        let logs = store
            .list_group_wake_logs(Some("qq-main"), Some("G1"), 10)
            .unwrap();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].id, "w1");
        let now = DateTime::parse_from_rfc3339("2026-12-28T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(store.prune_group_wake_logs(3, now).unwrap(), 1);
        let logs = store.list_group_wake_logs(None, None, 10).unwrap();
        assert_eq!(logs.len(), 1);
    }
}
