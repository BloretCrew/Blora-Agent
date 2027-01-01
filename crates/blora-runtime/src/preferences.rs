// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::Runtime;
use blora_types::{BloraError, Result, SessionId};

impl Runtime {
    pub fn tui_shadow_evaluation(&self) -> Result<bool> {
        self.store.tui_shadow_evaluation()
    }

    pub fn set_tui_shadow_evaluation(&self, enabled: bool) -> Result<()> {
        self.store.set_tui_shadow_evaluation(enabled)
    }

    pub fn clear_shadow_evaluations_older_than(&self, days: u32) -> Result<usize> {
        if days == 0 || days > 3650 {
            return Err(blora_types::BloraError::storage(
                "shadow retention must be between 1 and 3650 days",
            ));
        }
        let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(days));
        self.store
            .clear_shadow_evaluations_before(&cutoff.to_rfc3339())
    }

    pub fn list_shadow_evaluations(
        &self,
        limit: usize,
    ) -> Result<Vec<blora_storage::ShadowEvaluationSummary>> {
        self.store.list_shadow_evaluations(limit)
    }

    pub fn label_shadow_evaluation(&self, candidate_id: &str, verdict: &str) -> Result<()> {
        self.store.label_shadow_evaluation(candidate_id, verdict)
    }

    pub fn tui_editor_workspace(&self, workspace: &str) -> Result<Option<String>> {
        self.store.tui_editor_workspace(workspace)
    }
    pub fn set_tui_editor_workspace(&self, workspace: &str, state: &str) -> Result<()> {
        self.store.set_tui_editor_workspace(workspace, state)
    }
    pub fn tui_reduce_motion(&self) -> Result<bool> {
        self.store.tui_reduce_motion()
    }
    pub fn set_tui_reduce_motion(&self, enabled: bool) -> Result<()> {
        self.store.set_tui_reduce_motion(enabled)
    }
    pub fn tui_message_roles(&self) -> Result<bool> {
        self.store.tui_message_roles()
    }

    pub fn set_tui_message_roles(&self, enabled: bool) -> Result<()> {
        self.store.set_tui_message_roles(enabled)
    }

    pub fn tui_permission_mode(&self) -> Result<Option<String>> {
        self.store.tui_permission_mode()
    }

    pub fn set_tui_permission_mode(&self, mode: &str) -> Result<()> {
        self.store.set_tui_permission_mode(mode)
    }

    pub fn tui_text_preference(&self, key: &str) -> Result<Option<String>> {
        self.store.tui_text_value(key)
    }

    pub fn set_tui_text_preference(&self, key: &str, value: &str) -> Result<()> {
        self.store.set_tui_text_value(key, value)
    }

    pub fn tui_workspace_default(
        &self,
        workspace: &str,
    ) -> Result<Option<blora_storage::WorkspaceDefault>> {
        self.store.tui_workspace_default(workspace)
    }

    pub fn set_tui_workspace_default(
        &self,
        workspace: &str,
        provider: &str,
        model: &str,
    ) -> Result<()> {
        self.store
            .set_tui_workspace_default(workspace, provider, model)
    }

    /// Defaults applied when a brand-new conversation is opened (empty = 跟随默认).
    pub fn new_session_defaults(&self) -> Result<blora_storage::NewSessionDefaults> {
        Ok(blora_storage::NewSessionDefaults {
            mode: self
                .store
                .tui_text_value("new-session-mode")?
                .unwrap_or_default(),
            permission_mode: self
                .store
                .tui_text_value("new-session-permission")?
                .unwrap_or_default(),
            provider: self
                .store
                .tui_text_value("new-session-provider")?
                .unwrap_or_default(),
            model: self
                .store
                .tui_text_value("new-session-model")?
                .unwrap_or_default(),
        })
    }

    /// Validate and persist new-conversation defaults. `model` accepts a bare model id
    /// when `provider` is given, or `"provider/model"` / `"provider::model"`.
    pub fn save_new_session_defaults(
        &self,
        defaults: &blora_storage::NewSessionDefaults,
    ) -> Result<()> {
        const MAX_FIELD: usize = 200;
        let mode = defaults.mode.trim();
        if mode.len() > MAX_FIELD {
            return Err(BloraError::Other("new_session_mode 过长".to_owned()));
        }
        let mode = if mode.is_empty() {
            String::new()
        } else {
            blora_types::Mode::parse(mode)?.as_str().to_owned()
        };
        let permission = defaults.permission_mode.trim();
        if permission.len() > MAX_FIELD {
            return Err(BloraError::Other("new_session_permission 过长".to_owned()));
        }
        let permission = if permission.is_empty() {
            String::new()
        } else {
            crate::PermissionMode::parse(permission)
                .ok_or_else(|| BloraError::Other(format!("unknown permission_mode: {permission}")))?
                .as_str()
                .to_owned()
        };
        let (provider, model) = normalize_new_session_model(&defaults.provider, &defaults.model)?;
        if provider.len() > MAX_FIELD || model.len() > MAX_FIELD {
            return Err(BloraError::Other("默认模型名称过长".to_owned()));
        }
        self.store.set_tui_text_value("new-session-mode", &mode)?;
        self.store
            .set_tui_text_value("new-session-permission", &permission)?;
        self.store
            .set_tui_text_value("new-session-provider", &provider)?;
        self.store.set_tui_text_value("new-session-model", &model)?;
        Ok(())
    }

    /// Apply configured new-conversation routing/permission onto a just-created session.
    /// Returns the permission mode that was applied, if any.
    pub fn apply_new_session_defaults(
        &self,
        session_id: &SessionId,
        workspace: &str,
    ) -> Result<Option<crate::PermissionMode>> {
        let defaults = self.new_session_defaults()?;
        if !defaults.model.trim().is_empty() {
            self.set_session_routing(session_id, defaults.provider.trim(), defaults.model.trim())?;
        } else if let Some(ws) = self.tui_workspace_default(workspace)?
            && !ws.provider.trim().is_empty()
            && !ws.model.trim().is_empty()
        {
            self.set_session_routing(session_id, ws.provider.trim(), ws.model.trim())?;
        }
        if defaults.permission_mode.trim().is_empty() {
            return Ok(None);
        }
        let mode = crate::PermissionMode::parse(&defaults.permission_mode)
            .ok_or_else(|| BloraError::Other("invalid stored new-session permission".to_owned()))?;
        self.set_permission_mode(session_id, mode, "user")?;
        Ok(Some(mode))
    }
}

fn normalize_new_session_model(provider: &str, model: &str) -> Result<(String, String)> {
    let provider = provider.trim();
    let model = model.trim();
    if model.is_empty() {
        return Ok((String::new(), String::new()));
    }
    // An explicit provider wins so model ids that contain a slash (e.g. CrewRouter's
    // "anthropic/claude-sonnet-4") are not mis-split into a bogus provider.
    if !provider.is_empty() {
        return Ok((provider.to_owned(), model.to_owned()));
    }
    let explicit = model
        .split_once("::")
        .or_else(|| model.split_once('/'))
        .filter(|(p, m)| !p.trim().is_empty() && !m.trim().is_empty());
    if let Some((p, m)) = explicit {
        return Ok((p.trim().to_owned(), m.trim().to_owned()));
    }
    Err(BloraError::Other(
        "默认模型请写成 provider/model 格式（例如 crewrouter/gpt-5）".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_defaults_round_trip_and_validate() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        assert_eq!(
            runtime.new_session_defaults().unwrap(),
            blora_storage::NewSessionDefaults::default()
        );
        runtime
            .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                mode: "agent".to_owned(),
                permission_mode: "acceptEdits".to_owned(),
                provider: "".to_owned(),
                model: "crewrouter/gpt-5".to_owned(),
            })
            .unwrap();
        let saved = runtime.new_session_defaults().unwrap();
        assert_eq!(saved.mode, "agent");
        assert_eq!(saved.permission_mode, "acceptEdits");
        assert_eq!(saved.provider, "crewrouter");
        assert_eq!(saved.model, "gpt-5");

        assert!(
            runtime
                .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                    mode: "not-a-mode".to_owned(),
                    ..saved.clone()
                })
                .is_err()
        );
        assert!(
            runtime
                .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                    provider: "".to_owned(),
                    model: "bare-model".to_owned(),
                    ..Default::default()
                })
                .is_err()
        );

        let id = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: "/tmp/ns".to_owned(),
                mode: blora_types::Mode::Agent,
                parent_session_id: None,
            })
            .unwrap();
        let applied = runtime.apply_new_session_defaults(&id, "/tmp/ns").unwrap();
        assert_eq!(applied.map(|m| m.as_str()), Some("acceptEdits"));
        let proj = runtime.show_session(&id).unwrap();
        assert_eq!(proj.provider.as_deref(), Some("crewrouter"));
        assert_eq!(proj.model.as_deref(), Some("gpt-5"));

        // Explicit provider + model id containing a slash must round-trip intact.
        runtime
            .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                provider: "crewrouter".to_owned(),
                model: "anthropic/claude-sonnet-4".to_owned(),
                ..saved
            })
            .unwrap();
        let slashed = runtime.new_session_defaults().unwrap();
        assert_eq!(slashed.provider, "crewrouter");
        assert_eq!(slashed.model, "anthropic/claude-sonnet-4");
    }
}
