// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Per-purpose model routing: each background or auxiliary LLM call can be
//! bound to its own provider/model instead of inheriting the main conversation
//! route. Unset purposes keep the existing inheritance behavior.

use std::collections::BTreeMap;

use blora_types::{BloraError, Result};
use serde::{Deserialize, Serialize};

use crate::RunOptions;
use crate::Runtime;

/// Stored under this key in `tui_text_preferences`.
pub const MODEL_ROUTES_KEY: &str = "model-routes";
const MAX_FIELD: usize = 200;
const MAX_ROUTES_JSON: usize = 16 * 1024;

/// Caller-side purposes that can have a dedicated model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelPurpose {
    Subagent,
    Title,
    Compact,
    Recap,
    Review,
    TurnLimit,
    GitCommit,
    WakeClassifier,
    Suggest,
}

impl ModelPurpose {
    pub const ALL: [Self; 9] = [
        Self::Subagent,
        Self::Title,
        Self::Compact,
        Self::Recap,
        Self::Review,
        Self::TurnLimit,
        Self::GitCommit,
        Self::WakeClassifier,
        Self::Suggest,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Subagent => "subagent",
            Self::Title => "title",
            Self::Compact => "compact",
            Self::Recap => "recap",
            Self::Review => "review",
            Self::TurnLimit => "turn-limit",
            Self::GitCommit => "git-commit",
            Self::WakeClassifier => "wake-classifier",
            Self::Suggest => "suggest",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        Self::ALL.into_iter().find(|purpose| purpose.id() == value)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Subagent => "子代理",
            Self::Title => "自动标题",
            Self::Compact => "上下文压缩",
            Self::Recap => "完成度复查",
            Self::Review => "权限复核",
            Self::TurnLimit => "轮次上限审查",
            Self::GitCommit => "Git 提交信息",
            Self::WakeClassifier => "群聊唤醒判定",
            Self::Suggest => "输入建议",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Subagent => "子代理、工作流与团队任务使用的模型",
            Self::Title => "为新对话自动生成标题",
            Self::Compact => "自动或手动压缩上下文时的摘要模型",
            Self::Recap => "运行结束前的完成度复查",
            Self::Review => "权限影子评估与命令独立复核",
            Self::TurnLimit => "达到轮次上限时的继续/停止审查",
            Self::GitCommit => "根据改动生成 Git 提交信息",
            Self::WakeClassifier => "群聊判断是否需要唤醒助手",
            Self::Suggest => "输入建议（功能尚未实现，仅预留配置）",
        }
    }
}

impl Serialize for ModelPurpose {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for ModelPurpose {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown model purpose: {value}")))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRoute {
    pub provider: String,
    pub model: String,
}

pub type ModelRoutes = BTreeMap<ModelPurpose, ModelRoute>;

fn validate_field(name: &str, value: &str) -> Result<String> {
    let value = value.trim();
    if value.len() > MAX_FIELD || value.chars().any(char::is_control) {
        return Err(BloraError::Other(format!("invalid model route {name}")));
    }
    Ok(value.to_owned())
}

pub fn parse_model_routes(raw: Option<&str>) -> ModelRoutes {
    let Some(raw) = raw else {
        return BTreeMap::new();
    };
    let Ok(stored) = serde_json::from_str::<BTreeMap<String, ModelRoute>>(raw) else {
        return BTreeMap::new();
    };
    let mut routes = BTreeMap::new();
    for (key, route) in stored {
        let Some(purpose) = ModelPurpose::parse(&key) else {
            continue;
        };
        if route.provider.trim().is_empty() || route.model.trim().is_empty() {
            continue;
        }
        routes.insert(
            purpose,
            ModelRoute {
                provider: route.provider.trim().to_owned(),
                model: route.model.trim().to_owned(),
            },
        );
    }
    routes
}

pub fn serialize_model_routes(routes: &ModelRoutes) -> Result<String> {
    let value = serde_json::to_string(routes)
        .map_err(|error| BloraError::Other(format!("serialize model routes: {error}")))?;
    if value.len() > MAX_ROUTES_JSON {
        return Err(BloraError::Other(
            "model routes payload too large".to_owned(),
        ));
    }
    Ok(value)
}

impl Runtime {
    pub fn model_routes(&self) -> Result<ModelRoutes> {
        let raw = self.store.tui_text_value(MODEL_ROUTES_KEY)?;
        Ok(parse_model_routes(raw.as_deref()))
    }

    pub fn model_route(&self, purpose: ModelPurpose) -> Result<Option<ModelRoute>> {
        Ok(self.model_routes()?.remove(&purpose))
    }

    /// Set or clear (empty `model`) the model used for `purpose`.
    pub fn set_model_route(
        &self,
        purpose: ModelPurpose,
        provider: &str,
        model: &str,
    ) -> Result<()> {
        let mut routes = self.model_routes()?;
        let model = validate_field("model", model)?;
        if model.is_empty() {
            routes.remove(&purpose);
        } else {
            let provider = validate_field("provider", provider)?;
            if provider.is_empty() {
                return Err(BloraError::Other(
                    "model route provider is required when model is set".to_owned(),
                ));
            }
            routes.insert(purpose, ModelRoute { provider, model });
        }
        self.store
            .set_tui_text_value(MODEL_ROUTES_KEY, &serialize_model_routes(&routes)?)
    }

    pub fn clear_model_routes(&self) -> Result<()> {
        self.store.set_tui_text_value(MODEL_ROUTES_KEY, "{}")
    }

    /// Overwrite the provider/model on `options` when `purpose` has a route.
    pub fn apply_purpose_route(&self, options: &mut RunOptions, purpose: ModelPurpose) {
        if purpose == ModelPurpose::Suggest {
            return;
        }
        if let Ok(Some(route)) = self.model_route(purpose) {
            options.provider = route.provider;
            options.model = route.model;
        }
    }

    /// Build a standalone provider + model for `purpose`; `None` when unset or
    /// the provider cannot be constructed (callers fall back to their default).
    #[allow(dead_code)]
    pub(crate) fn purpose_provider(
        &self,
        purpose: ModelPurpose,
        passport_token: Option<&str>,
    ) -> Option<(Box<dyn blora_model::Provider>, String)> {
        let route = self.model_route(purpose).ok().flatten()?;
        let options = RunOptions {
            passport_user_token: passport_token.map(str::to_owned),
            ..RunOptions::default()
        };
        let provider = self
            .provider_chain(&options, &route.provider)
            .ok()?
            .into_iter()
            .next()?;
        Some((provider, route.model))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use blora_model::{Completion, CompletionRequest, Provider, StreamEvent};
    use blora_types::{CancelToken, Result};

    use super::*;

    /// Provider that records every request and replies with fixed text.
    struct CaptureProvider {
        name: &'static str,
        reply: &'static str,
        requests: Mutex<Vec<CompletionRequest>>,
    }

    impl CaptureProvider {
        fn new(name: &'static str, reply: &'static str) -> Arc<Self> {
            Arc::new(Self {
                name,
                reply,
                requests: Mutex::new(Vec::new()),
            })
        }

        fn models(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|request| request.model.clone())
                .collect()
        }
    }

    impl Provider for CaptureProvider {
        fn name(&self) -> &str {
            self.name
        }

        fn complete(
            &self,
            request: &CompletionRequest,
            _cancel: &CancelToken,
            on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
        ) -> Result<Completion> {
            self.requests.lock().unwrap().push(request.clone());
            on_event(StreamEvent::TextDelta(self.reply.to_owned()))?;
            Ok(Completion {
                text: self.reply.to_owned(),
                finish_reason: "stop".to_owned(),
                ..Completion::default()
            })
        }
    }

    fn register(runtime: &Runtime, name: &str, provider: Arc<CaptureProvider>) {
        runtime
            .test_purpose_providers
            .lock()
            .unwrap()
            .insert(name.to_owned(), provider);
    }

    fn install_main(runtime: &Runtime, provider: Arc<CaptureProvider>) {
        *runtime.test_provider.lock().unwrap() = Some(provider);
    }

    #[test]
    fn routes_round_trip_and_clear() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        assert!(runtime.model_routes().unwrap().is_empty());
        runtime
            .set_model_route(
                ModelPurpose::Subagent,
                "crewrouter",
                "anthropic/claude-sonnet-4",
            )
            .unwrap();
        runtime
            .set_model_route(ModelPurpose::Title, "openai", "gpt-4.1-mini")
            .unwrap();
        let routes = runtime.model_routes().unwrap();
        assert_eq!(routes.len(), 2);
        assert_eq!(
            routes.get(&ModelPurpose::Subagent).unwrap().model,
            "anthropic/claude-sonnet-4"
        );
        runtime
            .set_model_route(ModelPurpose::Title, "", "")
            .unwrap();
        assert!(runtime.model_route(ModelPurpose::Title).unwrap().is_none());
        assert!(
            runtime
                .model_route(ModelPurpose::Subagent)
                .unwrap()
                .is_some()
        );

        assert!(
            runtime
                .set_model_route(ModelPurpose::Recap, "", "gpt-5")
                .is_err()
        );
        assert!(
            runtime
                .set_model_route(ModelPurpose::Recap, "crewrouter", "bad\nmodel")
                .is_err()
        );

        let mut options = RunOptions::default();
        runtime.apply_purpose_route(&mut options, ModelPurpose::Title);
        assert!(options.model.is_empty());
        runtime.apply_purpose_route(&mut options, ModelPurpose::Subagent);
        assert_eq!(options.provider, "crewrouter");
        assert_eq!(options.model, "anthropic/claude-sonnet-4");

        runtime.clear_model_routes().unwrap();
        assert!(runtime.model_routes().unwrap().is_empty());
    }

    #[test]
    fn parse_ignores_unknown_and_incomplete_entries() {
        let raw = r#"{"subagent":{"provider":"p","model":"m"},"future":{"provider":"p","model":"m"},"title":{"provider":"","model":"m"}}"#;
        let routes = parse_model_routes(Some(raw));
        assert_eq!(routes.len(), 1);
        assert!(routes.contains_key(&ModelPurpose::Subagent));
        assert!(parse_model_routes(Some("not json")).is_empty());
    }

    #[test]
    fn git_commit_message_uses_route_only_when_configured() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(dir.path())
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::write(dir.path().join("a.txt"), "hello world").unwrap();

        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let main = CaptureProvider::new("main", "feat: main");
        let routed = CaptureProvider::new("routed", "feat: routed");
        super::tests::install_main(&runtime, main.clone());
        register(&runtime, "test-git", routed.clone());

        // No route: the main provider/model answers, unchanged behavior.
        let options = RunOptions {
            provider: "main-provider".to_owned(),
            model: "main-model".to_owned(),
            ..RunOptions::default()
        };
        let message = runtime
            .generate_git_commit_message(dir.path(), &options)
            .unwrap();
        assert_eq!(message, "feat: main");
        assert_eq!(main.models(), vec!["main-model".to_owned()]);
        assert!(routed.requests.lock().unwrap().is_empty());

        // With a GitCommit route: the routed provider/model answers.
        runtime
            .set_model_route(ModelPurpose::GitCommit, "test-git", "commit-model")
            .unwrap();
        let message = runtime
            .generate_git_commit_message(dir.path(), &options)
            .unwrap();
        assert_eq!(message, "feat: routed");
        assert_eq!(routed.models(), vec!["commit-model".to_owned()]);
        assert_eq!(main.models().len(), 1);
    }

    #[test]
    fn title_generation_uses_route_and_falls_back_when_unset() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let session = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: "/tmp/title-route".to_owned(),
                mode: blora_types::Mode::Agent,
                parent_session_id: None,
            })
            .unwrap();
        let main = CaptureProvider::new("main", "Main Title");
        let routed = CaptureProvider::new("routed", "Routed Title");
        super::tests::install_main(&runtime, main.clone());
        register(&runtime, "test-title", routed.clone());
        let options = RunOptions {
            provider: "main-provider".to_owned(),
            model: "main-model".to_owned(),
            ..RunOptions::default()
        };

        // Auto title uses the main provider when no route is configured.
        let projection = runtime.show_session(&session).unwrap();
        runtime
            .maybe_generate_run_title(
                &session,
                &projection,
                true,
                main.as_ref(),
                "main-model",
                "hello world",
                &CancelToken::new(),
                Some(&options),
            )
            .unwrap();
        assert_eq!(
            runtime
                .show_session(&session)
                .unwrap()
                .session
                .unwrap()
                .title
                .as_deref(),
            Some("Main Title")
        );
        assert!(routed.requests.lock().unwrap().is_empty());

        // A second session with no title yet picks up the routed Title provider/model.
        runtime
            .set_model_route(ModelPurpose::Title, "test-title", "title-model")
            .unwrap();
        let other = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: "/tmp/title-route".to_owned(),
                mode: blora_types::Mode::Agent,
                parent_session_id: None,
            })
            .unwrap();
        let projection = runtime.show_session(&other).unwrap();
        runtime
            .maybe_generate_run_title(
                &other,
                &projection,
                true,
                main.as_ref(),
                "main-model",
                "hello world again",
                &CancelToken::new(),
                Some(&options),
            )
            .unwrap();
        assert_eq!(
            runtime
                .show_session(&other)
                .unwrap()
                .session
                .unwrap()
                .title
                .as_deref(),
            Some("Routed Title")
        );
        assert_eq!(routed.models(), vec!["title-model".to_owned()]);
        assert_eq!(main.models().len(), 1);
    }

    #[test]
    fn subagent_uses_route_and_parent_unaffected() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let main = CaptureProvider::new("main", "parent answer");
        let routed = CaptureProvider::new("routed", "child answer");
        install_main(&runtime, main.clone());
        register(&runtime, "test-sub", routed.clone());
        let workspace = tempfile::tempdir().unwrap();
        let parent = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: workspace.path().to_string_lossy().into_owned(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime
            .set_model_route(ModelPurpose::Subagent, "test-sub", "child-model")
            .unwrap();
        let report = runtime
            .spawn_subagent(
                &parent,
                "worker",
                "do the task",
                &RunOptions {
                    provider: "main-provider".to_owned(),
                    model: "parent-model".to_owned(),
                    max_turns: 2,
                    ..RunOptions::default()
                },
                &CancelToken::new(),
            )
            .unwrap();
        assert!(report.contains("child answer"), "{report}");
        assert_eq!(routed.models(), vec!["child-model".to_owned()]);
        assert!(main.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn manual_compaction_uses_route_provider_when_configured() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let session = runtime
            .create_session(blora_storage::CreateSession {
                title: Some("compact".to_owned()),
                workspace_path: "/tmp/compact-route".to_owned(),
                mode: blora_types::Mode::Agent,
                parent_session_id: None,
            })
            .unwrap();
        for i in 0..6 {
            runtime
                .emit(
                    &session,
                    None,
                    None,
                    blora_events::KnownPayload::UserInput(blora_events::UserInput {
                        text: format!("message {i} {}", "x".repeat(400)),
                        ..Default::default()
                    }),
                )
                .unwrap();
        }
        let routed = CaptureProvider::new(
            "routed",
            "## Goal\nCompact\n## Progress\nDone\n## Next steps\nContinue",
        );
        register(&runtime, "test-compact", routed.clone());
        runtime
            .set_model_route(ModelPurpose::Compact, "test-compact", "compact-model")
            .unwrap();
        let _ = runtime.compact(&session);
        assert_eq!(
            routed.models().first().map(String::as_str),
            Some("compact-model")
        );
    }
}
