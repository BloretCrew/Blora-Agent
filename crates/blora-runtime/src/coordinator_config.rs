// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Runtime context-compilation configuration mapping.

use super::*;

pub(super) fn resolve_run_model(
    options: &RunOptions,
    projection: &SessionProjection,
    provider_name: &str,
    configured_default: Option<String>,
) -> String {
    if !options.model.trim().is_empty() {
        options.model.clone()
    } else if let Some(saved) = projection
        .model
        .as_deref()
        .filter(|model| !model.trim().is_empty())
    {
        saved.to_owned()
    } else if options.mock || provider_name == "mock" {
        "mock".to_owned()
    } else if provider_name == "blora" {
        blora_model::PASSPORT_MODEL_NAME.to_owned()
    } else {
        configured_default.unwrap_or_else(|| "gpt-4o-mini".to_owned())
    }
}

impl Runtime {
    pub(super) fn provider_chain(
        &self,
        options: &RunOptions,
        requested: &str,
    ) -> Result<Vec<Box<dyn Provider>>> {
        #[cfg(test)]
        if let Some(mock) = self.test_provider.lock().unwrap().clone() {
            return Ok(vec![Box::new(SharedProvider(mock))]);
        }
        match &self.config.provider {
            ProviderSource::FromEnvironment => Ok(resolve_provider_chain(
                options.mock,
                requested,
                options.passport_user_token.as_deref(),
            )),
            ProviderSource::Explicit(provider) => {
                Ok(vec![Box::new(SharedProvider(provider.clone()))])
            }
            ProviderSource::Chain(providers) => Ok(providers
                .iter()
                .map(|provider| Box::new(SharedProvider(provider.clone())) as Box<dyn Provider>)
                .collect()),
            ProviderSource::Disabled => Err(BloraError::Provider(
                "no model provider is configured for this SDK agent".to_owned(),
            )),
        }
    }

    pub(super) fn compile_options(&self) -> CompileOptions {
        let (home, use_env_home) = match &self.config.home {
            HomeMode::EnvironmentDefault => (None, self.config.inherit_env),
            HomeMode::Explicit(path) => (Some(path.clone()), false),
            HomeMode::Disabled => (None, false),
        };
        CompileOptions {
            include_rules: self.config.context.include_rules
                && self.config.features.workspace_rules,
            include_skills: self.config.context.include_skills && self.config.features.skills,
            include_memory: self.config.context.include_memory && self.config.features.memory,
            home: self.config.context.home.clone().or(home),
            use_env_home,
            stable_prompt: self.config.prompt.system.clone(),
            mode_label: self.config.prompt.mode_label.clone(),
            ..CompileOptions::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(model: &str, mock: bool) -> RunOptions {
        RunOptions {
            model: model.to_owned(),
            mock,
            auto_approve: false,
            interactive: false,
            max_turns: DEFAULT_MAX_TURNS,
            provider: String::new(),
            read_only: false,
            worktree: false,
            passport_user_token: None,
            permission: None,
            can_ask: false,
            attachments: Vec::new(),
            output_schema: None,
            tool_allowlist: None,
            tool_denylist: std::collections::BTreeSet::new(),
            model_token_limits: Default::default(),
        }
    }

    #[test]
    fn run_model_prefers_explicit_then_session_then_provider_defaults() {
        let mut projection = SessionProjection::default();
        assert_eq!(
            resolve_run_model(&options("explicit", false), &projection, "mock", None),
            "explicit"
        );
        projection.model = Some("saved".to_owned());
        assert_eq!(
            resolve_run_model(
                &options("", false),
                &projection,
                "openai",
                Some("default".to_owned())
            ),
            "saved"
        );
        projection.model = None;
        assert_eq!(
            resolve_run_model(&options("", true), &projection, "openai", None),
            "mock"
        );
        assert_eq!(
            resolve_run_model(
                &options("", false),
                &projection,
                "openai",
                Some("default".to_owned())
            ),
            "default"
        );
        assert_eq!(
            resolve_run_model(&options("", false), &projection, "openai", None),
            "gpt-4o-mini"
        );
    }
}
