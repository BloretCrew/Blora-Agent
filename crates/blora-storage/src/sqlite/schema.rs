// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;

const SCHEMA_SQL: &str = include_str!("../schema.sql");

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    // Run the idempotent schema even when a migration version is already
    // recorded: local v14 introduced the request ledger, while the remote
    // schema used v14 for column additions and advanced through v19.
    conn.execute_batch(SCHEMA_SQL)
        .map_err(BloraError::storage)?;
    let now = Utc::now().to_rfc3339();
    for version in [1, 2, 3] {
        record_migration(conn, version, &now)?;
    }
    let _ = conn.execute("ALTER TABLE tasks ADD COLUMN cron TEXT", []);
    for version in [4, 5, 6, 7] {
        record_migration(conn, version, &now)?;
    }
    let _ = conn.execute("ALTER TABLE sessions ADD COLUMN user_id TEXT", []);
    record_migration(conn, 8, &now)?;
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
    for version in [9, 10, 11, 12] {
        record_migration(conn, version, &now)?;
    }
    crate::search::ensure_index(conn)?;
    record_migration(conn, 13, &now)?;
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
    for version in [14, 15, 16, 17] {
        record_migration(conn, version, &now)?;
    }
    let _ = conn.execute(
        "ALTER TABLE agents ADD COLUMN summary_delivered INTEGER NOT NULL DEFAULT 0",
        [],
    );
    record_migration(conn, 18, &now)?;
    let _ = conn.execute("ALTER TABLE team_tasks ADD COLUMN column_id TEXT", []);
    record_migration(conn, 19, &now)?;
    let _ = conn.execute("ALTER TABLE agents ADD COLUMN owner_pid INTEGER", []);
    record_migration(conn, 20, &now)?;
    let _ = conn.execute(
        "ALTER TABLE agents ADD COLUMN cancel_requested INTEGER NOT NULL DEFAULT 0",
        [],
    );
    record_migration(conn, 21, &now)?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(BloraError::storage)?;
    let has_workspace_read_only = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('agents') WHERE name = 'workspace_read_only')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(BloraError::storage)?;
    if !has_workspace_read_only {
        tx.execute(
            "ALTER TABLE agents ADD COLUMN workspace_read_only INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(BloraError::storage)?;
    }
    record_migration(&tx, 22, &now)?;
    let has_steer_agent = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('steers') WHERE name = 'agent_id')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(BloraError::storage)?;
    if !has_steer_agent {
        tx.execute("ALTER TABLE steers ADD COLUMN agent_id TEXT", [])
            .map_err(BloraError::storage)?;
    }
    record_migration(&tx, 23, &now)?;
    let has_task_mock = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'mock')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(BloraError::storage)?;
    if has_task_mock {
        tx.execute("ALTER TABLE tasks DROP COLUMN mock", [])
            .map_err(BloraError::storage)?;
    }
    record_migration(&tx, 24, &now)?;
    // The idempotent schema above creates web_access_settings for existing homes.
    record_migration(&tx, 25, &now)?;
    // Legacy raw `auto` was a bypass alias. Preserve the old session permission.
    for statement in [
        "UPDATE session_settings SET value='bypassPermissions' WHERE key='permission_mode' AND lower(trim(value))='auto'",
        "UPDATE session_settings SET value='default' WHERE key='permission.before_plan' AND lower(trim(value))='auto'",
        "UPDATE sessions SET permission_mode='bypassPermissions' WHERE lower(trim(permission_mode))='auto'",
    ] {
        tx.execute(
            &format!(
                "{statement} AND NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version=26)"
            ),
            [],
        )
        .map_err(BloraError::storage)?;
    }
    record_migration(&tx, 26, &now)?;
    // Extend steers in place so legacy writers (including agent steers) keep working.
    if !tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('steers') WHERE name = 'status')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(BloraError::storage)?
    {
        tx.execute_batch(
            "ALTER TABLE steers ADD COLUMN mode TEXT NOT NULL DEFAULT 'steer';
             ALTER TABLE steers ADD COLUMN attachments TEXT NOT NULL DEFAULT '[]';
             ALTER TABLE steers ADD COLUMN client_message_id TEXT NOT NULL DEFAULT '';
             ALTER TABLE steers ADD COLUMN owner_pid INTEGER;
             ALTER TABLE steers ADD COLUMN submission_hash TEXT;
             ALTER TABLE steers ADD COLUMN status TEXT NOT NULL DEFAULT 'pending';
             UPDATE steers SET status='delivered' WHERE consumed_at IS NOT NULL;",
        )
        .map_err(BloraError::storage)?;
    }
    tx.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_steers_client_message
         ON steers(session_id, client_message_id) WHERE client_message_id <> '';
         CREATE INDEX IF NOT EXISTS idx_steers_claimed_owner ON steers(owner_pid) WHERE status='claimed';",
    )
    .map_err(BloraError::storage)?;
    record_migration(&tx, 27, &now)?;
    inbox::recover_abandoned(&tx)?;
    tx.commit().map_err(BloraError::storage)
}

fn record_migration(conn: &Connection, version: u32, now: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
        params![version, now],
    )
    .map_err(BloraError::storage)?;
    Ok(())
}
