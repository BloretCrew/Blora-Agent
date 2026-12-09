// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_types::{BloraError, Result};
use rusqlite::OptionalExtension;

use crate::SqliteStore;

impl SqliteStore {
    pub fn tui_editor_workspace(&self, workspace: &str) -> Result<Option<String>> {
        self.lock()
            .query_row(
                "SELECT state FROM tui_editor_workspaces WHERE workspace = ?1",
                [workspace],
                |row| row.get(0),
            )
            .optional()
            .map_err(BloraError::storage)
    }
    pub fn set_tui_editor_workspace(&self, workspace: &str, state: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO tui_editor_workspaces (workspace, state) VALUES (?1, ?2) ON CONFLICT(workspace) DO UPDATE SET state = excluded.state",
            [workspace, state],
        ).map_err(BloraError::storage)?;
        Ok(())
    }
    pub fn tui_reduce_motion(&self) -> Result<bool> {
        self.lock()
            .query_row(
                "SELECT value FROM tui_preferences WHERE key = 'reduce-motion'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map(|value| value.unwrap_or(false))
            .map_err(BloraError::storage)
    }
    pub fn set_tui_reduce_motion(&self, enabled: bool) -> Result<()> {
        self.lock().execute("INSERT INTO tui_preferences (key, value) VALUES ('reduce-motion', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [enabled]).map_err(BloraError::storage)?;
        Ok(())
    }
    pub fn tui_message_roles(&self) -> Result<bool> {
        self.lock()
            .query_row(
                "SELECT value FROM tui_preferences WHERE key = 'message-roles'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map(|value| value.unwrap_or(true))
            .map_err(BloraError::storage)
    }

    pub fn set_tui_message_roles(&self, enabled: bool) -> Result<()> {
        self.lock()
            .execute(
                "INSERT INTO tui_preferences (key, value) VALUES ('message-roles', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [enabled],
            )
            .map_err(BloraError::storage)?;
        Ok(())
    }

    fn tui_string_preference(&self, key: &str, fallback: &str) -> Result<String> {
        Ok(self
            .lock()
            .query_row(
                "SELECT value FROM tui_preferences WHERE key = ?1",
                [key],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(BloraError::storage)?
            .unwrap_or_else(|| fallback.to_owned()))
    }

    fn set_tui_string_preference(&self, key: &str, value: &str) -> Result<()> {
        self.lock()
            .execute(
                "INSERT INTO tui_preferences (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [key, value],
            )
            .map_err(BloraError::storage)?;
        Ok(())
    }

    /// Sidebar view: `status` (default), `projects`, or `tabs`.
    pub fn tui_sidebar_mode(&self) -> Result<String> {
        let mode = self.tui_string_preference("sidebar-mode", "status")?;
        Ok(match mode.as_str() {
            "status" | "projects" | "tabs" => mode,
            _ => "status".to_owned(),
        })
    }

    pub fn set_tui_sidebar_mode(&self, mode: &str) -> Result<()> {
        let mode = match mode {
            "status" | "projects" | "tabs" => mode,
            other => {
                return Err(BloraError::Other(format!("unknown sidebar mode: {other}")));
            }
        };
        self.set_tui_string_preference("sidebar-mode", mode)
    }

    /// Attention scope: `all` (default, cross-project) or `current-project`.
    pub fn tui_sidebar_attention_scope(&self) -> Result<String> {
        let scope = self.tui_string_preference("sidebar-attention-scope", "all")?;
        Ok(match scope.as_str() {
            "all" | "current-project" => scope,
            _ => "all".to_owned(),
        })
    }

    pub fn set_tui_sidebar_attention_scope(&self, scope: &str) -> Result<()> {
        let scope = match scope {
            "all" | "current-project" => scope,
            other => {
                return Err(BloraError::Other(format!(
                    "unknown sidebar attention scope: {other}"
                )));
            }
        };
        self.set_tui_string_preference("sidebar-attention-scope", scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_workspaces_are_independent_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("editor.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.tui_editor_workspace("a").unwrap(), None);
        store.set_tui_editor_workspace("a", "first").unwrap();
        store.set_tui_editor_workspace("b", "second").unwrap();
        store.set_tui_editor_workspace("a", "updated").unwrap();
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.tui_editor_workspace("a").unwrap().as_deref(),
            Some("updated")
        );
        assert_eq!(
            store.tui_editor_workspace("b").unwrap().as_deref(),
            Some("second")
        );
    }
    #[test]
    fn message_roles_default_to_visible_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        assert!(store.tui_message_roles().unwrap());
        store.set_tui_message_roles(false).unwrap();
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert!(!store.tui_message_roles().unwrap());
        store.set_tui_message_roles(true).unwrap();
        assert!(store.tui_message_roles().unwrap());
    }
    #[test]
    fn reduced_editor_motion_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("motion.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        assert!(!store.tui_reduce_motion().unwrap());
        store.set_tui_reduce_motion(true).unwrap();
        drop(store);
        assert!(
            SqliteStore::open(&path)
                .unwrap()
                .tui_reduce_motion()
                .unwrap()
        );
    }

    #[test]
    fn sidebar_preferences_default_and_validate_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sidebar.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.tui_sidebar_mode().unwrap(), "status");
        assert_eq!(store.tui_sidebar_attention_scope().unwrap(), "all");
        store.set_tui_sidebar_mode("tabs").unwrap();
        store
            .set_tui_sidebar_attention_scope("current-project")
            .unwrap();
        assert!(store.set_tui_sidebar_mode("bogus").is_err());
        assert!(store.set_tui_sidebar_attention_scope("bogus").is_err());
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.tui_sidebar_mode().unwrap(), "tabs");
        assert_eq!(
            store.tui_sidebar_attention_scope().unwrap(),
            "current-project"
        );
    }
}
