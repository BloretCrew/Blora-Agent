// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session-independent display preferences shared by local and daemon TUI backends.

pub trait DisplayPreferencesBackend {
    fn reduce_motion(&self) -> Result<bool, String>;
    fn set_reduce_motion(&self, enabled: bool) -> Result<(), String>;
    fn message_roles(&self) -> Result<bool, String>;
    fn set_message_roles(&self, enabled: bool) -> Result<(), String>;
    fn permission_mode(&self) -> Result<Option<blora_policy::PermissionMode>, String> {
        Ok(None)
    }
    fn set_permission_mode(&self, mode: blora_policy::PermissionMode) -> Result<(), String> {
        let _ = mode;
        Ok(())
    }
    fn permission_shadow_evaluation(&self) -> Result<bool, String> {
        Ok(false)
    }
    fn set_permission_shadow_evaluation(&self, enabled: bool) -> Result<(), String> {
        let _ = enabled;
        Ok(())
    }

    fn label_permission_shadow_evaluation(
        &self,
        candidate_id: &str,
        verdict: &str,
    ) -> Result<(), String> {
        let _ = (candidate_id, verdict);
        Err("shadow labels are unavailable".to_owned())
    }
    fn permission_shadow_evaluations(
        &self,
    ) -> Result<Vec<crate::daemon_client::PermissionShadowEvaluation>, String> {
        Ok(Vec::new())
    }
    /// Provider/model new sessions in `workspace` should inherit. Backends
    /// without persistence return `None`.
    fn workspace_default(&self, workspace: &str) -> Result<Option<(String, String)>, String> {
        let _ = workspace;
        Ok(None)
    }
    fn set_workspace_default(
        &self,
        workspace: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let _ = (workspace, provider, model);
        Ok(())
    }
    fn complete_onboarding(&self, version: u32) -> Result<(), String> {
        let _ = version;
        Ok(())
    }
    fn new_session_defaults(&self) -> Result<blora_storage::NewSessionDefaults, String> {
        Ok(blora_storage::NewSessionDefaults::default())
    }
    fn save_new_session_defaults(
        &self,
        defaults: &blora_storage::NewSessionDefaults,
    ) -> Result<blora_storage::NewSessionDefaults, String> {
        let _ = defaults;
        Ok(blora_storage::NewSessionDefaults::default())
    }

    fn appearance(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
        Ok(std::collections::BTreeMap::new())
    }

    fn set_appearance(
        &self,
        fields: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        let _ = fields;
        Ok(())
    }

    fn model_routes(&self) -> Result<blora_runtime::ModelRoutes, String> {
        Ok(std::collections::BTreeMap::new())
    }

    fn set_model_route(
        &self,
        purpose: blora_runtime::ModelPurpose,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let _ = (purpose, provider, model);
        Ok(())
    }

    fn clear_model_routes(&self) -> Result<(), String> {
        Ok(())
    }
}

impl DisplayPreferencesBackend for blora_runtime::Runtime {
    fn reduce_motion(&self) -> Result<bool, String> {
        blora_runtime::Runtime::tui_reduce_motion(self).map_err(|error| error.to_string())
    }

    fn set_reduce_motion(&self, enabled: bool) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_reduce_motion(self, enabled)
            .map_err(|error| error.to_string())
    }

    fn message_roles(&self) -> Result<bool, String> {
        blora_runtime::Runtime::tui_message_roles(self).map_err(|error| error.to_string())
    }

    fn set_message_roles(&self, enabled: bool) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_message_roles(self, enabled)
            .map_err(|error| error.to_string())
    }

    fn permission_mode(&self) -> Result<Option<blora_policy::PermissionMode>, String> {
        let stored =
            blora_runtime::Runtime::tui_permission_mode(self).map_err(|error| error.to_string())?;
        match stored {
            Some(value) => blora_policy::PermissionMode::parse(&value)
                .map(Some)
                .ok_or_else(|| format!("unknown stored permission mode: {value}")),
            None => Ok(None),
        }
    }

    fn set_permission_mode(&self, mode: blora_policy::PermissionMode) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_permission_mode(self, mode.as_str())
            .map_err(|error| error.to_string())
    }

    fn permission_shadow_evaluation(&self) -> Result<bool, String> {
        blora_runtime::Runtime::tui_shadow_evaluation(self).map_err(|error| error.to_string())
    }

    fn set_permission_shadow_evaluation(&self, enabled: bool) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_shadow_evaluation(self, enabled)
            .map_err(|error| error.to_string())
    }
    fn label_permission_shadow_evaluation(
        &self,
        candidate_id: &str,
        verdict: &str,
    ) -> Result<(), String> {
        blora_runtime::Runtime::label_shadow_evaluation(self, candidate_id, verdict)
            .map_err(|error| error.to_string())
    }
    fn permission_shadow_evaluations(
        &self,
    ) -> Result<Vec<crate::daemon_client::PermissionShadowEvaluation>, String> {
        blora_runtime::Runtime::list_shadow_evaluations(self, 3)
            .map(|records| records.into_iter().map(Into::into).collect())
            .map_err(|error| error.to_string())
    }
    fn workspace_default(&self, workspace: &str) -> Result<Option<(String, String)>, String> {
        blora_runtime::Runtime::tui_workspace_default(self, workspace)
            .map(|default| default.map(|item| (item.provider, item.model)))
            .map_err(|error| error.to_string())
    }

    fn set_workspace_default(
        &self,
        workspace: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_workspace_default(self, workspace, provider, model)
            .map_err(|error| error.to_string())
    }

    fn complete_onboarding(&self, version: u32) -> Result<(), String> {
        blora_runtime::Runtime::complete_tui_onboarding(self, version)
            .map_err(|error| error.to_string())
    }

    fn new_session_defaults(&self) -> Result<blora_storage::NewSessionDefaults, String> {
        blora_runtime::Runtime::new_session_defaults(self).map_err(|error| error.to_string())
    }

    fn save_new_session_defaults(
        &self,
        defaults: &blora_storage::NewSessionDefaults,
    ) -> Result<blora_storage::NewSessionDefaults, String> {
        blora_runtime::Runtime::save_new_session_defaults(self, defaults)
            .map_err(|error| error.to_string())?;
        DisplayPreferencesBackend::new_session_defaults(self)
    }

    fn appearance(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
        const KEYS: [&str; 10] = [
            "theme_palette",
            "theme_scheme",
            "focus_mode",
            "hide_empty_sessions",
            "hide_tools",
            "image_protocol",
            "inline_video",
            "user_message_tint",
            "markdown_block_spacing",
            "info_panel_bars",
        ];
        let mut out = std::collections::BTreeMap::new();
        for key in KEYS {
            if let Some(value) = self
                .tui_text_preference(&format!("appearance-{key}"))
                .map_err(|error| error.to_string())?
            {
                out.insert(key.to_owned(), value);
            }
        }
        Ok(out)
    }

    fn set_appearance(
        &self,
        fields: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        for (key, value) in fields {
            self.set_tui_text_preference(&format!("appearance-{key}"), value)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn model_routes(&self) -> Result<blora_runtime::ModelRoutes, String> {
        blora_runtime::Runtime::model_routes(self).map_err(|error| error.to_string())
    }

    fn set_model_route(
        &self,
        purpose: blora_runtime::ModelPurpose,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        blora_runtime::Runtime::set_model_route(self, purpose, provider, model)
            .map_err(|error| error.to_string())
    }

    fn clear_model_routes(&self) -> Result<(), String> {
        blora_runtime::Runtime::clear_model_routes(self).map_err(|error| error.to_string())
    }
}

impl DisplayPreferencesBackend for crate::daemon_client::DaemonClient {
    fn reduce_motion(&self) -> Result<bool, String> {
        self.tui_preferences()
            .map(|preferences| preferences.reduce_motion)
            .map_err(|error| error.to_string())
    }

    fn set_reduce_motion(&self, enabled: bool) -> Result<(), String> {
        self.update_tui_preferences(Some(enabled), None, None, None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn message_roles(&self) -> Result<bool, String> {
        self.tui_preferences()
            .map(|preferences| preferences.message_roles)
            .map_err(|error| error.to_string())
    }

    fn set_message_roles(&self, enabled: bool) -> Result<(), String> {
        self.update_tui_preferences(None, Some(enabled), None, None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn permission_mode(&self) -> Result<Option<blora_policy::PermissionMode>, String> {
        let stored = self
            .tui_preferences()
            .map_err(|error| error.to_string())?
            .permission_mode;
        match stored {
            Some(value) => blora_policy::PermissionMode::parse(&value)
                .map(Some)
                .ok_or_else(|| format!("unknown stored permission mode: {value}")),
            None => Ok(None),
        }
    }

    fn set_permission_mode(&self, mode: blora_policy::PermissionMode) -> Result<(), String> {
        let preferences = self
            .update_tui_preferences(None, None, None, Some(mode.as_str()))
            .map_err(|error| error.to_string())?;
        match preferences.permission_mode.as_deref() {
            Some(saved) if blora_policy::PermissionMode::parse(saved) == Some(mode) => Ok(()),
            _ => Err("daemon did not confirm the saved permission mode".to_owned()),
        }
    }

    fn permission_shadow_evaluation(&self) -> Result<bool, String> {
        self.tui_preferences()
            .map(|preferences| preferences.permission_shadow_evaluation)
            .map_err(|error| error.to_string())
    }

    fn set_permission_shadow_evaluation(&self, enabled: bool) -> Result<(), String> {
        let preferences =
            crate::daemon_client::DaemonClient::set_permission_shadow_evaluation(self, enabled)
                .map_err(|error| error.to_string())?;
        if preferences.permission_shadow_evaluation == enabled {
            Ok(())
        } else {
            Err("daemon did not confirm shadow preference".to_owned())
        }
    }

    fn label_permission_shadow_evaluation(
        &self,
        candidate_id: &str,
        verdict: &str,
    ) -> Result<(), String> {
        crate::daemon_client::DaemonClient::label_permission_shadow_evaluation(
            self,
            candidate_id,
            verdict,
        )
        .map_err(|error| error.to_string())
    }

    fn permission_shadow_evaluations(
        &self,
    ) -> Result<Vec<crate::daemon_client::PermissionShadowEvaluation>, String> {
        self.tui_preferences()
            .map(|preferences| preferences.permission_shadow_evaluations)
            .map_err(|error| error.to_string())
    }

    fn workspace_default(&self, workspace: &str) -> Result<Option<(String, String)>, String> {
        self.tui_workspace_default(workspace)
            .map_err(|error| error.to_string())
    }

    fn set_workspace_default(
        &self,
        workspace: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        self.update_tui_workspace_default(workspace, provider, model)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn complete_onboarding(&self, version: u32) -> Result<(), String> {
        self.update_tui_preferences(None, None, Some(version), None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn new_session_defaults(&self) -> Result<blora_storage::NewSessionDefaults, String> {
        self.tui_preferences()
            .map(|p| blora_storage::NewSessionDefaults {
                mode: p.new_session_mode,
                permission_mode: p.new_session_permission_mode,
                provider: p.new_session_provider,
                model: p.new_session_model,
            })
            .map_err(|error| error.to_string())
    }

    fn save_new_session_defaults(
        &self,
        defaults: &blora_storage::NewSessionDefaults,
    ) -> Result<blora_storage::NewSessionDefaults, String> {
        // Send provider and model separately so model ids containing `/` (CrewRouter style)
        // are preserved intact by the daemon.
        self.update_new_session_defaults(
            defaults.mode.trim(),
            defaults.permission_mode.trim(),
            defaults.provider.trim(),
            defaults.model.trim(),
        )
        .map(|p| blora_storage::NewSessionDefaults {
            mode: p.new_session_mode,
            permission_mode: p.new_session_permission_mode,
            provider: p.new_session_provider,
            model: p.new_session_model,
        })
        .map_err(|error| error.to_string())
    }

    fn appearance(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
        self.tui_preferences()
            .map(|preferences| preferences.appearance)
            .map_err(|error| error.to_string())
    }

    fn set_appearance(
        &self,
        fields: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.update_tui_appearance(fields)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn model_routes(&self) -> Result<blora_runtime::ModelRoutes, String> {
        let preferences = self.tui_preferences().map_err(|error| error.to_string())?;
        let mut routes = blora_runtime::ModelRoutes::new();
        for (key, route) in preferences.model_routes {
            let Some(purpose) = blora_runtime::ModelPurpose::parse(&key) else {
                continue;
            };
            if route.provider.trim().is_empty() || route.model.trim().is_empty() {
                continue;
            }
            routes.insert(
                purpose,
                blora_runtime::ModelRoute {
                    provider: route.provider,
                    model: route.model,
                },
            );
        }
        Ok(routes)
    }

    fn set_model_route(
        &self,
        purpose: blora_runtime::ModelPurpose,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        self.update_tui_model_routes(serde_json::json!({
            purpose.id(): { "provider": provider, "model": model }
        }))
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    fn clear_model_routes(&self) -> Result<(), String> {
        self.update_tui_model_routes(serde_json::json!({}))
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// Caches the daemon's preference snapshot in memory and replays writes in a
/// background thread so settings clicks never wait on HTTP in the UI thread.
pub(crate) struct CachedDisplayPreferences {
    state: std::sync::Mutex<CachedPrefsState>,
    tx: std::sync::mpsc::Sender<PrefWrite>,
}

struct CachedPrefsState {
    reduce_motion: Option<bool>,
    message_roles: Option<bool>,
    permission_mode: Option<blora_policy::PermissionMode>,
    permission_shadow: Option<bool>,
    shadow_evaluations: Option<Vec<crate::daemon_client::PermissionShadowEvaluation>>,
    new_session: Option<blora_storage::NewSessionDefaults>,
    appearance: Option<std::collections::BTreeMap<String, String>>,
    model_routes: Option<blora_runtime::ModelRoutes>,
    workspace_defaults: std::collections::HashMap<String, Option<(String, String)>>,
}

enum PrefWrite {
    ReduceMotion(bool),
    MessageRoles(bool),
    PermissionMode(blora_policy::PermissionMode),
    ShadowEvaluation(bool),
    ShadowLabel(String, String),
    NewSession(blora_storage::NewSessionDefaults),
    Appearance(std::collections::BTreeMap<String, String>),
    ModelRoute(blora_runtime::ModelPurpose, String, String),
    ClearModelRoutes,
    WorkspaceDefault(String, String, String),
}

fn routes_from_prefs(
    preferences: &crate::daemon_client::TuiPreferences,
) -> blora_runtime::ModelRoutes {
    let mut routes = blora_runtime::ModelRoutes::new();
    for (key, route) in &preferences.model_routes {
        let Some(purpose) = blora_runtime::ModelPurpose::parse(key) else {
            continue;
        };
        if route.provider.trim().is_empty() || route.model.trim().is_empty() {
            continue;
        }
        routes.insert(
            purpose,
            blora_runtime::ModelRoute {
                provider: route.provider.clone(),
                model: route.model.clone(),
            },
        );
    }
    routes
}

impl CachedDisplayPreferences {
    pub(crate) fn from_client(client: crate::daemon_client::DaemonClient) -> Self {
        let prefs = client.tui_preferences().ok();
        let reduce_motion = prefs.as_ref().map(|p| p.reduce_motion);
        let message_roles = prefs.as_ref().map(|p| p.message_roles);
        let permission_mode = prefs.as_ref().and_then(|p| {
            p.permission_mode
                .as_deref()
                .and_then(blora_policy::PermissionMode::parse)
        });
        let permission_shadow = prefs.as_ref().map(|p| p.permission_shadow_evaluation);
        let shadow_evaluations = prefs
            .as_ref()
            .map(|p| p.permission_shadow_evaluations.clone());
        let new_session = prefs.as_ref().map(|p| blora_storage::NewSessionDefaults {
            mode: p.new_session_mode.clone(),
            permission_mode: p.new_session_permission_mode.clone(),
            provider: p.new_session_provider.clone(),
            model: p.new_session_model.clone(),
        });
        let appearance = prefs.as_ref().map(|p| p.appearance.clone());
        let model_routes = prefs.as_ref().map(routes_from_prefs);
        let (tx, rx) = std::sync::mpsc::channel::<PrefWrite>();
        std::thread::spawn(move || {
            while let Ok(write) = rx.recv() {
                match write {
                    PrefWrite::ReduceMotion(v) => {
                        let _ = client.update_tui_preferences(Some(v), None, None, None);
                    }
                    PrefWrite::MessageRoles(v) => {
                        let _ = client.update_tui_preferences(None, Some(v), None, None);
                    }
                    PrefWrite::PermissionMode(v) => {
                        let _ = client.update_tui_preferences(None, None, None, Some(v.as_str()));
                    }
                    PrefWrite::ShadowEvaluation(v) => {
                        let _ =
                            crate::daemon_client::DaemonClient::set_permission_shadow_evaluation(
                                &client, v,
                            );
                    }
                    PrefWrite::ShadowLabel(candidate, verdict) => {
                        let _ =
                            crate::daemon_client::DaemonClient::label_permission_shadow_evaluation(
                                &client, &candidate, &verdict,
                            );
                    }
                    PrefWrite::NewSession(defaults) => {
                        let _ = client.update_new_session_defaults(
                            defaults.mode.trim(),
                            defaults.permission_mode.trim(),
                            defaults.provider.trim(),
                            defaults.model.trim(),
                        );
                    }
                    PrefWrite::Appearance(fields) => {
                        let _ = client.update_tui_appearance(&fields);
                    }
                    PrefWrite::ModelRoute(purpose, provider, model) => {
                        let _ = client.update_tui_model_routes(serde_json::json!({
                            purpose.id(): { "provider": provider, "model": model }
                        }));
                    }
                    PrefWrite::ClearModelRoutes => {
                        let _ = client.update_tui_model_routes(serde_json::json!({}));
                    }
                    PrefWrite::WorkspaceDefault(workspace, provider, model) => {
                        let _ = client.update_tui_workspace_default(&workspace, &provider, &model);
                    }
                }
            }
        });
        Self {
            state: std::sync::Mutex::new(CachedPrefsState {
                reduce_motion,
                message_roles,
                permission_mode,
                permission_shadow,
                shadow_evaluations,
                new_session,
                appearance,
                model_routes,
                workspace_defaults: std::collections::HashMap::new(),
            }),
            tx,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CachedPrefsState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl DisplayPreferencesBackend for CachedDisplayPreferences {
    fn reduce_motion(&self) -> Result<bool, String> {
        Ok(self.lock().reduce_motion.unwrap_or(false))
    }

    fn set_reduce_motion(&self, enabled: bool) -> Result<(), String> {
        self.lock().reduce_motion = Some(enabled);
        let _ = self.tx.send(PrefWrite::ReduceMotion(enabled));
        Ok(())
    }

    fn message_roles(&self) -> Result<bool, String> {
        Ok(self.lock().message_roles.unwrap_or(true))
    }

    fn set_message_roles(&self, enabled: bool) -> Result<(), String> {
        self.lock().message_roles = Some(enabled);
        let _ = self.tx.send(PrefWrite::MessageRoles(enabled));
        Ok(())
    }

    fn permission_mode(&self) -> Result<Option<blora_policy::PermissionMode>, String> {
        Ok(self.lock().permission_mode)
    }

    fn set_permission_mode(&self, mode: blora_policy::PermissionMode) -> Result<(), String> {
        self.lock().permission_mode = Some(mode);
        let _ = self.tx.send(PrefWrite::PermissionMode(mode));
        Ok(())
    }

    fn permission_shadow_evaluation(&self) -> Result<bool, String> {
        Ok(self.lock().permission_shadow.unwrap_or(false))
    }

    fn set_permission_shadow_evaluation(&self, enabled: bool) -> Result<(), String> {
        self.lock().permission_shadow = Some(enabled);
        let _ = self.tx.send(PrefWrite::ShadowEvaluation(enabled));
        Ok(())
    }

    fn label_permission_shadow_evaluation(
        &self,
        candidate_id: &str,
        verdict: &str,
    ) -> Result<(), String> {
        if let Some(records) = self.lock().shadow_evaluations.as_mut() {
            if let Some(row) = records
                .iter_mut()
                .find(|row| row.candidate_id == candidate_id)
            {
                row.human_verdict = Some(verdict.to_owned());
            }
        }
        let _ = self.tx.send(PrefWrite::ShadowLabel(
            candidate_id.to_owned(),
            verdict.to_owned(),
        ));
        Ok(())
    }

    fn permission_shadow_evaluations(
        &self,
    ) -> Result<Vec<crate::daemon_client::PermissionShadowEvaluation>, String> {
        Ok(self.lock().shadow_evaluations.clone().unwrap_or_default())
    }

    fn workspace_default(&self, workspace: &str) -> Result<Option<(String, String)>, String> {
        Ok(self
            .lock()
            .workspace_defaults
            .get(workspace)
            .cloned()
            .flatten())
    }

    fn set_workspace_default(
        &self,
        workspace: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        self.lock().workspace_defaults.insert(
            workspace.to_owned(),
            Some((provider.to_owned(), model.to_owned())),
        );
        let _ = self.tx.send(PrefWrite::WorkspaceDefault(
            workspace.to_owned(),
            provider.to_owned(),
            model.to_owned(),
        ));
        Ok(())
    }

    fn new_session_defaults(&self) -> Result<blora_storage::NewSessionDefaults, String> {
        Ok(self.lock().new_session.clone().unwrap_or_default())
    }

    fn save_new_session_defaults(
        &self,
        defaults: &blora_storage::NewSessionDefaults,
    ) -> Result<blora_storage::NewSessionDefaults, String> {
        self.lock().new_session = Some(defaults.clone());
        let _ = self.tx.send(PrefWrite::NewSession(defaults.clone()));
        Ok(defaults.clone())
    }

    fn appearance(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
        Ok(self.lock().appearance.clone().unwrap_or_default())
    }

    fn set_appearance(
        &self,
        fields: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        {
            let mut guard = self.lock();
            let appearance = guard.appearance.get_or_insert_with(Default::default);
            for (key, value) in fields {
                appearance.insert(key.clone(), value.clone());
            }
        }
        let _ = self.tx.send(PrefWrite::Appearance(fields.clone()));
        Ok(())
    }

    fn model_routes(&self) -> Result<blora_runtime::ModelRoutes, String> {
        Ok(self.lock().model_routes.clone().unwrap_or_default())
    }

    fn set_model_route(
        &self,
        purpose: blora_runtime::ModelPurpose,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        {
            let mut guard = self.lock();
            let routes = guard.model_routes.get_or_insert_with(Default::default);
            let provider = provider.trim();
            let model = model.trim();
            if model.is_empty() {
                routes.remove(&purpose);
            } else if !provider.is_empty() {
                routes.insert(
                    purpose,
                    blora_runtime::ModelRoute {
                        provider: provider.to_owned(),
                        model: model.to_owned(),
                    },
                );
            }
        }
        let _ = self.tx.send(PrefWrite::ModelRoute(
            purpose,
            provider.trim().to_owned(),
            model.trim().to_owned(),
        ));
        Ok(())
    }

    fn clear_model_routes(&self) -> Result<(), String> {
        self.lock().model_routes = Some(Default::default());
        let _ = self.tx.send(PrefWrite::ClearModelRoutes);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;

    pub(crate) struct MemoryAppearancePrefs {
        values: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    }

    impl DisplayPreferencesBackend for MemoryAppearancePrefs {
        fn reduce_motion(&self) -> Result<bool, String> {
            Ok(false)
        }
        fn set_reduce_motion(&self, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn message_roles(&self) -> Result<bool, String> {
            Ok(true)
        }
        fn set_message_roles(&self, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn appearance(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
            Ok(self.values.lock().unwrap().clone())
        }
        fn set_appearance(
            &self,
            fields: &std::collections::BTreeMap<String, String>,
        ) -> Result<(), String> {
            let mut guard = self.values.lock().unwrap();
            for (k, v) in fields {
                guard.insert(k.clone(), v.clone());
            }
            Ok(())
        }
    }

    pub(crate) fn memory_prefs() -> MemoryAppearancePrefs {
        MemoryAppearancePrefs {
            values: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        }
    }
    use blora_storage::SqliteStore;
    use std::io::{Read, Write};

    #[test]
    fn old_daemon_preference_response_without_permission_mode_uses_no_override() {
        let old_response = serde_json::json!({
            "reduce_motion": false,
            "message_roles": true,
            "onboarding_version": 0
        });
        let preferences: crate::daemon_client::TuiPreferences =
            serde_json::from_value(old_response).unwrap();
        assert_eq!(preferences.permission_mode, None);
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut request_terminator_found = false;
        while !request_terminator_found {
            let mut byte = [0u8; 1];
            if stream.read_exact(&mut byte).is_err() {
                break;
            }
            bytes.push(byte[0]);
            request_terminator_found = bytes.ends_with(b"\r\n\r\n");
        }
        let headers = String::from_utf8_lossy(&bytes);
        let body_len = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let start = bytes.len();
        bytes.resize(start + body_len, 0);
        stream.read_exact(&mut bytes[start..]).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn daemon_display_preferences_get_and_patch_only_requested_fields() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let cases = [
                (
                    "GET /health",
                    None,
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "GET /api/tui/preferences",
                    None,
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":4,"permission_mode":null}"#,
                ),
                (
                    "GET /api/tui/preferences",
                    None,
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":4,"permission_mode":null}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    Some("reduce_motion"),
                    r#"{"reduce_motion":true,"message_roles":true,"onboarding_version":4}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    Some("message_roles"),
                    r#"{"reduce_motion":true,"message_roles":false,"onboarding_version":4}"#,
                ),
                (
                    "GET /api/tui/preferences",
                    None,
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":4}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    Some("permission_mode"),
                    r#"{"reduce_motion":true,"message_roles":false,"onboarding_version":4}"#,
                ),
            ];
            for (path, changed_field, response) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(request.starts_with(path), "{request}");
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer prefs-token")
                );
                if path.starts_with("POST") {
                    let body: serde_json::Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    match changed_field.unwrap() {
                        "reduce_motion" => {
                            assert_eq!(body["reduce_motion"], true);
                            assert!(body["message_roles"].is_null());
                        }
                        "message_roles" => {
                            assert!(body["reduce_motion"].is_null());
                            assert_eq!(body["message_roles"], false);
                        }
                        "permission_mode" => {
                            assert!(body["reduce_motion"].is_null());
                            assert!(body["message_roles"].is_null());
                            assert_eq!(body["permission_mode"], "auto");
                        }
                        _ => unreachable!(),
                    }
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
                stream.flush().unwrap();
            }
        });
        let client = crate::daemon_client::DaemonClient::connect_with_token(
            endpoint,
            Some("prefs-token".to_owned()),
        )
        .unwrap();
        assert!(!DisplayPreferencesBackend::reduce_motion(&client).unwrap());
        assert!(DisplayPreferencesBackend::message_roles(&client).unwrap());
        DisplayPreferencesBackend::set_reduce_motion(&client, true).unwrap();
        DisplayPreferencesBackend::set_message_roles(&client, false).unwrap();
        assert_eq!(
            DisplayPreferencesBackend::permission_mode(&client).unwrap(),
            None
        );
        assert!(
            DisplayPreferencesBackend::set_permission_mode(
                &client,
                blora_policy::PermissionMode::Auto
            )
            .is_err()
        );
        server.join().unwrap();
    }

    #[test]
    fn runtime_display_preferences_read_and_update_both_fields() {
        let runtime = blora_runtime::Runtime::new(SqliteStore::open_in_memory().unwrap());
        assert!(!DisplayPreferencesBackend::reduce_motion(&runtime).unwrap());
        assert!(DisplayPreferencesBackend::message_roles(&runtime).unwrap());
        assert_eq!(
            DisplayPreferencesBackend::permission_mode(&runtime).unwrap(),
            None
        );
        DisplayPreferencesBackend::set_permission_mode(
            &runtime,
            blora_policy::PermissionMode::AutoEdit,
        )
        .unwrap();
        assert_eq!(
            DisplayPreferencesBackend::permission_mode(&runtime).unwrap(),
            Some(blora_policy::PermissionMode::AutoEdit)
        );
        blora_runtime::Runtime::set_tui_permission_mode(&runtime, "not-a-mode").unwrap();
        assert!(DisplayPreferencesBackend::permission_mode(&runtime).is_err());
        DisplayPreferencesBackend::set_reduce_motion(&runtime, true).unwrap();
        DisplayPreferencesBackend::set_message_roles(&runtime, false).unwrap();
        assert!(DisplayPreferencesBackend::reduce_motion(&runtime).unwrap());
        assert!(!DisplayPreferencesBackend::message_roles(&runtime).unwrap());
        assert!(!DisplayPreferencesBackend::permission_shadow_evaluation(&runtime).unwrap());
        DisplayPreferencesBackend::set_permission_shadow_evaluation(&runtime, true).unwrap();
        assert!(DisplayPreferencesBackend::permission_shadow_evaluation(&runtime).unwrap());
    }

    #[test]
    fn invalid_stored_permission_preference_returns_a_load_warning() {
        let runtime = blora_runtime::Runtime::new(SqliteStore::open_in_memory().unwrap());
        blora_runtime::Runtime::set_tui_permission_mode(&runtime, "corrupt-mode").unwrap();

        let error = DisplayPreferencesBackend::permission_mode(&runtime).unwrap_err();
        assert!(error.contains("corrupt-mode"));
    }

    #[test]
    fn runtime_display_preferences_round_trip_workspace_default() {
        let runtime = blora_runtime::Runtime::new(SqliteStore::open_in_memory().unwrap());
        assert_eq!(
            DisplayPreferencesBackend::workspace_default(&runtime, "/work/a").unwrap(),
            None
        );
        DisplayPreferencesBackend::set_workspace_default(&runtime, "/work/a", "crewrouter", "m1")
            .unwrap();
        assert_eq!(
            DisplayPreferencesBackend::workspace_default(&runtime, "/work/a").unwrap(),
            Some(("crewrouter".to_owned(), "m1".to_owned()))
        );
        assert_eq!(
            DisplayPreferencesBackend::workspace_default(&runtime, "/work/b").unwrap(),
            None
        );
    }

    #[test]
    fn daemon_workspace_default_round_trips_through_preferences_api() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let cases = [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist","tui.workspace_routing"]}"#,
                ),
                (
                    "GET /api/tui/preferences?workspace=%2Fwork%2Fa",
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":0,"workspace_provider":"crewrouter","workspace_model":"m1"}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":0,"workspace_provider":"blora","workspace_model":"blora"}"#,
                ),
            ];
            for (path, response) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(request.starts_with(path), "{request}");
                if path.starts_with("POST") {
                    let body: serde_json::Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(body["workspace"], "/work/a");
                    assert_eq!(body["provider"], "blora");
                    assert_eq!(body["model"], "blora");
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
        });
        let client = crate::daemon_client::DaemonClient::connect_with_token(
            endpoint,
            Some("prefs-token".to_owned()),
        )
        .unwrap();
        assert_eq!(
            DisplayPreferencesBackend::workspace_default(&client, "/work/a").unwrap(),
            Some(("crewrouter".to_owned(), "m1".to_owned()))
        );
        DisplayPreferencesBackend::set_workspace_default(&client, "/work/a", "blora", "blora")
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn daemon_without_workspace_capability_skips_preference_round_trip() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_http_request(&mut stream);
            assert!(request.starts_with("GET /health"), "{request}");
            let response = r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        });
        let client = crate::daemon_client::DaemonClient::connect_with_token(
            endpoint,
            Some("prefs-token".to_owned()),
        )
        .unwrap();
        assert_eq!(
            DisplayPreferencesBackend::workspace_default(&client, "/work/a").unwrap(),
            None
        );
        assert!(
            DisplayPreferencesBackend::set_workspace_default(&client, "/work/a", "p", "m").is_err()
        );
        server.join().unwrap();
    }

    #[test]
    fn cached_preferences_serve_reads_from_memory_and_write_in_background() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (tx_seen, rx_seen) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            // GET /health
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_http_request(&mut stream);
            assert!(request.starts_with("GET /health"), "{request}");
            let health = r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist","tui.workspace_routing"]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", health.len(), health).unwrap();
            // GET /api/tui/preferences
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_http_request(&mut stream);
            assert!(request.starts_with("GET /api/tui/preferences"), "{request}");
            let body = r#"{"reduce_motion":true,"message_roles":false,"permission_shadow_evaluation":false,"new_session_mode":"code","new_session_permission_mode":"auto","new_session_provider":"","new_session_model":"","appearance":{"theme_palette":"coral"},"model_routes":{"title":{"provider":"openai","model":"gpt-4o-mini"}},"onboarding_version":1}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            stream.flush().unwrap();
            // Subsequent writes may take arbitrarily long; cache must not block on them.
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf);
            let _ = tx_seen.send(());
            std::thread::sleep(Duration::from_millis(800));
        });
        let client =
            crate::daemon_client::DaemonClient::connect_with_token(endpoint, Some("t".to_owned()))
                .unwrap();
        let cached = CachedDisplayPreferences::from_client(client);
        assert!(cached.reduce_motion().unwrap());
        assert!(!cached.message_roles().unwrap());
        assert_eq!(
            cached
                .model_routes()
                .unwrap()
                .get(&blora_runtime::ModelPurpose::Title)
                .map(|r| r.model.as_str()),
            Some("gpt-4o-mini")
        );
        let start = std::time::Instant::now();
        cached.set_reduce_motion(false).unwrap();
        cached
            .set_model_route(blora_runtime::ModelPurpose::Subagent, "openai", "gpt-5")
            .unwrap();
        assert_eq!(
            start.elapsed().max(Duration::from_millis(0)).as_millis() < 50,
            true
        );
        assert!(!cached.reduce_motion().unwrap());
        assert_eq!(
            cached
                .model_routes()
                .unwrap()
                .get(&blora_runtime::ModelPurpose::Subagent)
                .map(|r| r.model.as_str()),
            Some("gpt-5")
        );
        assert!(rx_seen.recv_timeout(Duration::from_secs(2)).is_ok());
        drop(server.join());
    }
}
