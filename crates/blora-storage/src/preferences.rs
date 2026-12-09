// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_types::{BloraError, Result};
use rusqlite::OptionalExtension;

use crate::SqliteStore;

/// Provider/model a workspace remembers for its next new session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceDefault {
    pub provider: String,
    pub model: String,
}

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
    pub fn tui_workspace_default(&self, workspace: &str) -> Result<Option<WorkspaceDefault>> {
        self.lock()
            .query_row(
                "SELECT provider, model FROM tui_workspace_defaults WHERE workspace = ?1",
                [workspace],
                |row| {
                    Ok(WorkspaceDefault {
                        provider: row.get(0)?,
                        model: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(BloraError::storage)
    }
    pub fn set_tui_workspace_default(
        &self,
        workspace: &str,
        provider: &str,
        model: &str,
    ) -> Result<()> {
        self.lock().execute(
            "INSERT INTO tui_workspace_defaults (workspace, provider, model) VALUES (?1, ?2, ?3)
             ON CONFLICT(workspace) DO UPDATE SET provider = excluded.provider, model = excluded.model",
            [workspace, provider, model],
        ).map_err(BloraError::storage)?;
        Ok(())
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
    fn workspace_defaults_are_independent_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace-defaults.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(store.tui_workspace_default("a").unwrap(), None);
        store
            .set_tui_workspace_default("/work/a", "crewrouter", "model-one")
            .unwrap();
        store
            .set_tui_workspace_default("/work/b", "blora", "blora")
            .unwrap();
        store
            .set_tui_workspace_default("/work/a", "openai", "gpt-x")
            .unwrap();
        drop(store);
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.tui_workspace_default("/work/a").unwrap(),
            Some(WorkspaceDefault {
                provider: "openai".to_owned(),
                model: "gpt-x".to_owned(),
            })
        );
        assert_eq!(
            store.tui_workspace_default("/work/b").unwrap(),
            Some(WorkspaceDefault {
                provider: "blora".to_owned(),
                model: "blora".to_owned(),
            })
        );
        assert_eq!(store.tui_workspace_default("/work/c").unwrap(), None);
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
}
