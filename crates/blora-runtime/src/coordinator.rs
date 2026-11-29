// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_content::ToolOutcome;
use blora_context::{
    CompileOptions, EnvSnapshot, compile_messages_with_options, compile_messages_with_tools,
    estimate_messages,
};
use blora_events::{
    ArtifactCreated, ArtifactDeleted, ArtifactPresented, ArtifactUpdated, AssistantDelta,
    AssistantMessageCompleted, AssistantReasoning, ContextSnapshotCreated, EventEnvelope,
    HookCompleted, KnownPayload, ModeChanged, ModelRequested, ModelResponseCompleted, NewEvent,
    PermissionChanged, PlanModeChanged, PlanStep, PlanUpdated, ProviderChanged, RetryStarted,
    RoutingChanged, RunCancelRequested, RunCancelled, RunCompleted, RunCreated, RunFailed,
    RunStarted, SessionArchived, SessionCwdChanged, SessionResumed, SessionTitleChanged,
    StructuredOutput, ToolCompleted, ToolDiscovered, ToolFailed, ToolOutput, ToolRequested,
    ToolStarted, UsageRecorded, UserInput,
};
use blora_exec::{LocalBackend, ShellKind, WorktreeHandle, shell_cwd_after};
use blora_model::retry::{self, RetryClass};
use blora_model::{
    ChatMessage, Completion, CompletionRequest, Provider, StreamEvent, ToolCall, ToolDeclaration,
    resolve_provider_chain,
};
use blora_policy::{PermissionMode, Policy};
use blora_session::SessionProjection;
use blora_storage::{
    ArtifactRecord, CreateSession, CreateTask, RuntimeStore, SessionSummary, SqliteStore,
};
use blora_tools::ToolRegistry;
use blora_types::{
    AgentId, ArtifactId, BloraError, CancelToken, Mode, Result, RunId, SessionId, TurnId,
};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

use crate::catalog;
use crate::config::{HomeMode, ProviderSource, RuntimeConfig};
pub(crate) use crate::coordinator_helpers::derive_session_title;
use crate::coordinator_helpers::{
    CONTINUE_PROMPT, DOOM_LOOP_NUDGE, MAX_LENGTH_CONTINUATIONS, MAX_REASONING_CHARS,
    MAX_TOOL_RESULT_CHARS, SharedProvider, TURN_LIMIT_PROMPT, artifact_ext, artifact_mime,
    declared_tools, generate_session_title, hit_output_limit, parse_tool_arguments, render_plan,
    runtime_handled_tool, sleep_cancellable, spill_tool_output, validate_json, wall_clock_exceeded,
};
use crate::hooks::{self, HookDecision};
use crate::host_tools::{HostToolRegistry, KernelTool, KernelToolContext};

/// Default model turns per run. Each turn is one model call plus its tool batch.
pub const DEFAULT_MAX_TURNS: u32 = 40;

#[derive(Clone, Debug)]
pub struct MockRunOptions {
    pub model: String,
    pub chunks: Vec<String>,
}

impl Default for MockRunOptions {
    fn default() -> Self {
        Self {
            model: "mock".to_owned(),
            chunks: vec!["Hello".to_owned(), ", ".to_owned(), "world.".to_owned()],
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct WorkspaceInfo {
    pub path: String,
    pub files: String,
    pub entries: Vec<String>,
    pub git_status: String,
    pub git_branch_counts: String,
    pub git_diff: String,
    pub git_numstat: String,
    pub git_log: String,
    pub git_branch: String,
    pub git_stashes: String,
}

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub model: String,
    pub mock: bool,
    /// Legacy switch: `true` means [`PermissionMode::Yolo`] unless `permission`
    /// is set explicitly.
    pub auto_approve: bool,
    pub interactive: bool,
    pub max_turns: u32,
    pub provider: String,
    pub read_only: bool,
    pub worktree: bool,
    /// PassPort user token of the owner of this run; logged-in users default
    /// to the PassPort provider (`blora`) when no provider is requested.
    pub passport_user_token: Option<String>,
    /// Explicit permission mode. `None` derives from `read_only` / `auto_approve`.
    pub permission: Option<PermissionMode>,
    /// A person is watching and can answer `ask_user` questions. Independent
    /// of `interactive` (approvals): bypass-permission runs can still ask.
    pub can_ask: bool,
    /// Files or images attached to the user's prompt.
    pub attachments: Vec<blora_content::AttachmentRef>,
    /// Optional JSON schema for structured output.
    pub output_schema: Option<Value>,
}

impl RunOptions {
    /// Effective permission mode: explicit `permission` wins, then `read_only`
    /// forces plan mode, then the legacy `auto_approve` flag.
    #[must_use]
    pub fn permission_mode(&self) -> PermissionMode {
        if let Some(mode) = self.permission {
            return mode;
        }
        if self.read_only {
            return PermissionMode::Plan;
        }
        if self.auto_approve {
            PermissionMode::Yolo
        } else {
            PermissionMode::Ask
        }
    }
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            model: String::new(),
            mock: false,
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
        }
    }
}

#[derive(Clone)]
pub struct Runtime {
    pub(crate) store: std::sync::Arc<dyn RuntimeStore>,
    pub(crate) config: std::sync::Arc<RuntimeConfig>,
    custom_tools: std::sync::Arc<Mutex<HostToolRegistry>>,
    pub(crate) foreground_sessions: std::sync::Arc<Mutex<std::collections::HashSet<SessionId>>>,
    /// Live event subscribers (SSE, TUI). Lossy: a slow subscriber drops events
    /// and must resynchronise from the store, which it can always do.
    subscribers: std::sync::Arc<Mutex<Vec<SyncSender<EventEnvelope>>>>,
    /// Answers to open `ask_user` questions, keyed by request id. `None` is a dismissal.
    pub(crate) input_answers:
        std::sync::Arc<Mutex<std::collections::HashMap<String, Option<String>>>>,
    /// Scripted provider used by unit tests in place of the resolved chain.
    #[cfg(test)]
    pub(crate) test_provider: std::sync::Arc<Mutex<Option<std::sync::Arc<dyn Provider>>>>,
    /// Cancellation tokens for background subagents.
    pub(crate) subagent_cancels:
        std::sync::Arc<Mutex<std::collections::HashMap<AgentId, CancelToken>>>,
    pub(crate) subagent_handoffs:
        std::sync::Arc<Mutex<std::collections::HashMap<SessionId, String>>>,
    pub(crate) subagent_owners:
        std::sync::Arc<Mutex<std::collections::HashMap<SessionId, (SessionId, String)>>>,
}

impl Runtime {
    /// Historical constructor: environment-driven configuration.
    #[must_use]
    pub fn new(store: SqliteStore) -> Self {
        Self::with_config(store, RuntimeConfig::legacy())
    }

    /// Construct a runtime with explicit configuration.
    #[must_use]
    pub fn with_config(store: SqliteStore, config: RuntimeConfig) -> Self {
        Self::from_store(std::sync::Arc::new(store), config)
    }

    /// Construct a runtime over a custom object-safe store implementation.
    #[must_use]
    pub fn from_store(store: std::sync::Arc<dyn RuntimeStore>, config: RuntimeConfig) -> Self {
        Self {
            store,
            config: std::sync::Arc::new(config),
            custom_tools: std::sync::Arc::new(Mutex::new(HostToolRegistry::new())),
            foreground_sessions: std::sync::Arc::new(Mutex::new(std::collections::HashSet::new())),
            subscribers: std::sync::Arc::new(Mutex::new(Vec::new())),
            input_answers: std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
            #[cfg(test)]
            test_provider: std::sync::Arc::new(Mutex::new(None)),
            subagent_cancels: std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
            subagent_handoffs: std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
            subagent_owners: std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// The configuration this runtime was built with.
    #[must_use]
    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    /// Register a host-provided tool. Names must not collide with built-ins.
    pub fn register_tool(&self, tool: std::sync::Arc<dyn KernelTool>) -> Result<()> {
        let name = tool.declaration().name;
        if ToolRegistry::specs().iter().any(|spec| spec.name == name) {
            return Err(BloraError::Other(format!(
                "host tool `{name}` collides with a built-in tool"
            )));
        }
        self.custom_tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .register(tool)
    }

    fn host_tool(&self, name: &str) -> Option<std::sync::Arc<dyn KernelTool>> {
        self.custom_tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
    }

    fn host_tool_declarations(&self, read_only: bool, plan_mode: bool) -> Vec<ToolDeclaration> {
        let registry = self
            .custom_tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry
            .declarations()
            .into_iter()
            .filter(|declaration| {
                !self.config.tools.denylist.contains(&declaration.name)
                    && (!read_only || registry.is_read_only(&declaration.name))
                    && (!plan_mode
                        || registry.is_read_only(&declaration.name)
                        || declaration.name == "exit_plan_mode")
            })
            .collect()
    }

    fn tool_enabled(&self, name: &str) -> bool {
        if self.config.tools.denylist.contains(name) {
            return false;
        }
        if self.host_tool(name).is_some() {
            return true;
        }
        self.builtin_tool_enabled(name)
    }

    fn builtin_tool_enabled(&self, name: &str) -> bool {
        let features = &self.config.features;
        if self.config.web_profile_lock
            && matches!(
                name,
                "read_file"
                    | "write_file"
                    | "view_image"
                    | "list_dir"
                    | "search"
                    | "grep"
                    | "glob"
                    | "shell"
                    | "process"
                    | "notebook_edit"
                    | "lsp"
                    | "apply_patch"
                    | "git_worktree"
                    | "artifact"
                    | "remember"
                    | "recall"
                    | "forget"
                    | "skill"
                    | "skill_manage"
                    | "delegate"
                    | "subagent"
                    | "handoff"
                    | "execute_code"
                    | "browser"
                    | "computer"
                    | "generate_image"
                    | "edit_image"
                    | "generate_video"
                    | "text_to_speech"
                    | "vision_analyze"
                    | "read_document"
                    | "schedule"
                    | "schedule_task"
                    | "goal"
                    | "team"
                    | "team_task"
                    | "workflow"
                    | "session_search"
            )
        {
            return false;
        }
        if name == "execute_code" && !features.background_processes {
            return false;
        }
        if name == "skill" && (!features.skills || !self.config.context.include_skills) {
            return false;
        }
        if name == "skill_manage"
            && (!features.skills
                || !self.config.context.include_skills
                || matches!(self.config.home, HomeMode::Disabled))
        {
            return false;
        }
        if self.config.web_profile_lock {
            return false;
        }
        if !self.config.tools.allows(name) {
            return false;
        }
        if name.starts_with("mcp__")
            || name.starts_with("mcp_list_")
            || name.starts_with("mcp_read_")
            || name.starts_with("mcp_get_")
        {
            return features.mcp;
        }
        if name.starts_with("plugin__") {
            return features.plugins;
        }
        match name {
            "delegate" | "subagent" | "handoff" => features.subagents,
            "schedule" | "schedule_task" => features.scheduler,
            "goal" | "team" | "team_task" | "workflow" => features.subagents,
            "session_search" => features.subagents,
            "read_file" | "list_dir" | "search" | "grep" | "glob" | "view_image" => {
                self.config.context.git_snapshot
            }
            "remember" | "recall" | "forget" => {
                features.memory && self.config.context.include_memory
            }
            "skill" => features.skills && self.config.context.include_skills,
            "skill_manage" => {
                features.skills
                    && self.config.context.include_skills
                    && !matches!(self.config.home, HomeMode::Disabled)
            }
            "browser" | "computer" => features.background_processes,
            "process" => features.background_processes,
            "git_worktree" => features.worktree,
            "artifact" => features.background_processes,
            _ => true,
        }
    }

    fn compile_options(&self) -> CompileOptions {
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

    fn provider_chain(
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

    /// Receive every event appended by this runtime, across all sessions.
    #[must_use]
    pub fn subscribe(&self) -> Receiver<EventEnvelope> {
        let (tx, rx) = sync_channel(256);
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(tx);
        rx
    }

    /// Receive only events for one session. The underlying broadcast remains
    /// lossy; callers that need lossless delivery must use [`Self::events_after`].
    #[must_use]
    pub fn subscribe_session(&self, session_id: &SessionId) -> Receiver<EventEnvelope> {
        let source = self.subscribe();
        let wanted = session_id.clone();
        let (tx, rx) = sync_channel(256);
        std::thread::spawn(move || {
            while let Ok(event) = source.recv() {
                if event.session_id != wanted {
                    continue;
                }
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        rx
    }

    /// Events after `after_sequence` for one session, in order.
    pub fn events_after(
        &self,
        session_id: &SessionId,
        after_sequence: u64,
    ) -> Result<Vec<EventEnvelope>> {
        self.store.load_events_after(session_id, after_sequence)
    }

    pub(crate) fn notify(&self, event: &EventEnvelope) {
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        subscribers.retain(|tx| {
            !matches!(
                tx.try_send(event.clone()),
                Err(TrySendError::Disconnected(_))
            )
        });
    }

    /// Highest event sequence stored for the session (0 if none).
    pub fn last_sequence(&self, session_id: &SessionId) -> Result<u64> {
        self.store.last_sequence(session_id)
    }

    /// Bring a cached projection up to date by applying only new events.
    /// Falls back to a full rebuild when the cache cannot be advanced.
    /// Returns true when anything changed.
    pub fn refresh_projection(
        &self,
        session_id: &SessionId,
        projection: &mut SessionProjection,
    ) -> Result<bool> {
        if projection.last_sequence == 0 {
            *projection = self.store.load_projection(session_id)?;
            return Ok(true);
        }
        let fresh = self
            .store
            .load_events_after(session_id, projection.last_sequence)?;
        if fresh.is_empty() {
            return Ok(false);
        }
        for event in &fresh {
            if projection.apply(event).is_err() {
                *projection = self.store.load_projection(session_id)?;
                return Ok(true);
            }
        }
        Ok(true)
    }

    pub fn create_session(&self, spec: CreateSession) -> Result<SessionId> {
        let id = self.store.create_session(spec)?;
        if let Some(created) = self.store.load_events(&id)?.into_iter().next() {
            self.notify(&created);
        }
        hooks::fire_in(
            self.config.hooks_dir().as_deref(),
            hooks::SESSION_START,
            id.as_str(),
        );
        Ok(id)
    }

    /// Persist a mode switch so the next turns use the selected strategy.
    pub fn set_session_mode(&self, session_id: &SessionId, to: Mode) -> Result<()> {
        let projection = self.store.load_projection(session_id)?;
        let from = projection
            .session
            .ok_or_else(|| BloraError::Other("session missing".to_owned()))?
            .mode;
        if from == to {
            return Ok(());
        }
        self.emit(
            session_id,
            None,
            None,
            KnownPayload::ModeChanged(ModeChanged { from, to }),
        )
    }

    /// Persist a permission-mode switch for the session.
    pub fn set_permission_mode(
        &self,
        session_id: &SessionId,
        to: PermissionMode,
        source: &str,
    ) -> Result<()> {
        let from = self
            .store
            .get_session_setting(session_id, "permission_mode")?
            .and_then(|value| PermissionMode::parse(&value))
            .unwrap_or(PermissionMode::Ask);
        if from == to {
            return Ok(());
        }
        self.store
            .set_session_setting(session_id, "permission_mode", to.as_str())?;
        self.emit(
            session_id,
            None,
            None,
            KnownPayload::PermissionChanged(PermissionChanged {
                from: Some(from.as_str().to_owned()),
                to: to.as_str().to_owned(),
                source: Some(source.to_owned()),
            }),
        )?;
        self.emit(
            session_id,
            None,
            None,
            KnownPayload::PlanModeChanged(PlanModeChanged {
                entered: to == PermissionMode::Plan,
                reason: None,
            }),
        )
    }

    pub fn archive_session(&self, session_id: &SessionId) -> Result<()> {
        self.emit(
            session_id,
            None,
            None,
            KnownPayload::SessionArchived(SessionArchived {
                reason: Some("user".to_owned()),
            }),
        )
    }

    /// Record a provider/model switch on the session. Later runs use this
    /// routing until it is changed again.
    /// Persist a generated or explicitly selected session title.
    pub fn set_session_title(
        &self,
        session_id: &SessionId,
        title: impl Into<String>,
        generated: bool,
    ) -> Result<()> {
        let title = title.into();
        let title = title.trim();
        if title.is_empty() {
            return Err(BloraError::Other("session title is empty".to_owned()));
        }
        if generated {
            let projection = self.store.load_projection(session_id)?;
            if !self.session_needs_title(session_id, &projection)? {
                return Ok(());
            }
        }
        self.emit(
            session_id,
            None,
            None,
            KnownPayload::SessionTitleChanged(SessionTitleChanged {
                title: title.to_owned(),
                generated,
            }),
        )
    }

    pub(crate) fn session_needs_title(
        &self,
        session_id: &SessionId,
        projection: &SessionProjection,
    ) -> Result<bool> {
        let Some(session) = projection.session.as_ref() else {
            return Ok(false);
        };
        if session.parent_session_id.is_some() {
            return Ok(false);
        }
        match session.title.as_deref().map(str::trim) {
            None | Some("") => Ok(true),
            Some("tui" | "web" | "侧边对话" | "Side conversation") => {
                // Old clients stored their interface name as the initial title.
                // A later title event represents an intentional or generated name.
                Ok(!self
                    .store
                    .load_events(session_id)?
                    .iter()
                    .any(|event| event.event_type == "session.title.changed"))
            }
            Some(_) => Ok(false),
        }
    }

    /// Record a provider/model switch on the session. Later runs use this
    /// routing until it is changed again.
    pub fn set_session_routing(
        &self,
        session_id: &SessionId,
        to_provider: impl Into<String>,
        to_model: impl Into<String>,
    ) -> Result<()> {
        let to_provider = to_provider.into();
        let to_model = to_model.into();
        if to_provider.trim().is_empty() {
            return Err(BloraError::Other("provider is empty".to_owned()));
        }
        let projection = self.store.load_projection(session_id)?;
        let from_provider = projection.provider;
        let from_model = projection.model;
        if from_provider.as_deref() == Some(to_provider.as_str())
            && from_model.as_deref() == Some(to_model.as_str())
        {
            return Ok(());
        }
        self.emit(
            session_id,
            None,
            None,
            KnownPayload::RoutingChanged(RoutingChanged {
                from_provider,
                to_provider,
                from_model,
                to_model,
            }),
        )
    }

    pub fn resume_session(&self, session_id: &SessionId) -> Result<()> {
        self.emit(
            session_id,
            None,
            None,
            KnownPayload::SessionResumed(SessionResumed {
                reason: Some("user".to_owned()),
            }),
        )
    }

    pub fn export_session(&self, session_id: &SessionId) -> Result<serde_json::Value> {
        let events = self.events(session_id)?;
        serde_json::to_value(events).map_err(|err| BloraError::event(err.to_string()))
    }

    pub fn list_plugins(&self, workspace: &std::path::Path) -> Vec<crate::plugins::PluginSpec> {
        crate::plugins::load(workspace)
    }

    pub fn usage(&self, session_id: Option<&SessionId>) -> Result<blora_storage::UsageTotals> {
        self.store.usage_totals(session_id)
    }

    /// Daily token samples and session lifetimes for the usage dialog.
    pub fn usage_activity(&self) -> Result<blora_storage::UsageActivity> {
        self.store.usage_activity()
    }

    pub fn usage_activity_for_user(
        &self,
        user_id: Option<&str>,
        limit: usize,
    ) -> Result<blora_storage::UsageActivity> {
        self.store.usage_activity_for_user(user_id, limit)
    }

    /// Queue a user message to be delivered at the next safe point of a running
    /// session (between model turns). Safe to call from another thread.
    pub fn queue_steer(&self, session_id: &SessionId, message: &str) -> Result<()> {
        if message.trim().is_empty() {
            return Err(BloraError::Other("steer message is empty".to_owned()));
        }
        self.store.queue_steer(session_id, message.trim())
    }

    /// Branch, line counts, ahead/behind, and stashes for the header indicator.
    /// Does not list files or load the diff and log.
    pub fn git_indicator(&self, path: &std::path::Path) -> Result<blora_exec::GitIndicator> {
        let policy = Policy::new(path, true)?;
        LocalBackend::new(policy).git_indicator()
    }

    pub fn git_file_diff(&self, path: &std::path::Path, file: &str) -> Result<String> {
        LocalBackend::new(Policy::new(path, true)?).git_file_diff(file)
    }

    pub fn git_log(&self, path: &std::path::Path) -> Result<String> {
        LocalBackend::new(Policy::new(path, true)?).git_log()
    }

    pub fn workspace_info(&self, path: &std::path::Path) -> Result<WorkspaceInfo> {
        let policy = Policy::new(path, true)?;
        let backend = LocalBackend::new(policy);
        let files = backend.list_dir(".").unwrap_or_default();
        let entries = files
            .lines()
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        Ok(WorkspaceInfo {
            path: path.display().to_string(),
            files,
            entries,
            git_status: backend.git_status().unwrap_or_else(|err| err.to_string()),
            git_branch_counts: backend.git_branch_counts().unwrap_or_default(),
            git_diff: backend.git_diff().unwrap_or_else(|err| err.to_string()),
            git_numstat: backend.git_numstat().unwrap_or_default(),
            git_log: backend.git_log().unwrap_or_else(|err| err.to_string()),
            git_branch: backend.git_branch().unwrap_or_else(|err| err.to_string()),
            git_stashes: backend.git_stashes().unwrap_or_default(),
        })
    }

    /// Names in one workspace directory. Directory names end with `/`.
    /// `path` is relative to the workspace and cannot escape it.
    pub fn list_workspace_entries(
        &self,
        workspace: &std::path::Path,
        path: &str,
    ) -> Result<Vec<String>> {
        let policy = Policy::new(workspace, true)?;
        let backend = LocalBackend::new(policy);
        let requested = if path.trim().is_empty() {
            "."
        } else {
            path.trim()
        };
        let text = backend.list_dir(requested)?;
        Ok(text
            .lines()
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect())
    }

    pub fn generate_git_commit_message(
        &self,
        path: &std::path::Path,
        options: &RunOptions,
    ) -> Result<String> {
        let backend = LocalBackend::new(Policy::new(path, true)?);
        let context = backend.git_commit_context()?;
        self.generate_git_commit_message_from_context(&context, options)
    }

    pub fn generate_git_commit_message_selected(
        &self,
        path: &std::path::Path,
        files: &[String],
        options: &RunOptions,
    ) -> Result<String> {
        if files.is_empty() {
            return Err(BloraError::Other("请选择至少一个文件".to_owned()));
        }
        let backend = LocalBackend::new(Policy::new(path, true)?);
        let context = files
            .iter()
            .map(|file| {
                backend
                    .git_file_diff(file)
                    .map(|diff| format!("File: {file}\n{diff}"))
            })
            .collect::<Result<Vec<_>>>()?
            .join("\n");
        self.generate_git_commit_message_from_context(&context, options)
    }

    fn generate_git_commit_message_from_context(
        &self,
        context: &str,
        options: &RunOptions,
    ) -> Result<String> {
        let providers = self.provider_chain(options, &options.provider)?;
        let provider = &providers[0];
        if provider.name() == "mock" {
            return Err(BloraError::Provider(
                "请先配置可用的模型以生成提交信息".to_owned(),
            ));
        }
        let model = if !options.model.trim().is_empty() {
            options.model.clone()
        } else if provider.name() == "blora" {
            blora_model::PASSPORT_MODEL_NAME.to_owned()
        } else {
            self.config
                .default_model()
                .unwrap_or_else(|| "gpt-4o-mini".to_owned())
        };
        let request = CompletionRequest {
            model,
            messages: vec![
                ChatMessage::text(
                    "system",
                    "根据 Git 变更生成简洁准确的中文提交信息，仅输出一行提交主题，不要解释或使用 Markdown；不要猜测未展示的文件内容。",
                ),
                ChatMessage::text("user", context),
            ],
            max_output_tokens: Some(100),
            ..CompletionRequest::default()
        };
        let mut streamed = String::new();
        let completion = provider.complete(&request, &CancelToken::new(), &mut |event| {
            if let StreamEvent::TextDelta(delta) = event {
                streamed.push_str(&delta);
            }
            Ok(())
        })?;
        let text = if completion.text.trim().is_empty() {
            streamed.as_str()
        } else {
            completion.text.as_str()
        };
        let message = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim()
            .trim_matches(['\"', '`'])
            .to_owned();
        if message.is_empty() {
            return Err(BloraError::Provider("模型未生成提交信息".to_owned()));
        }
        Ok(message)
    }

    pub fn git_sync(&self, path: &std::path::Path, pull: bool) -> Result<String> {
        let backend = LocalBackend::new(Policy::new(path, true)?);
        backend.git_sync(pull)
    }

    pub fn git_commit_selected(
        &self,
        path: &std::path::Path,
        message: &str,
        selected: &[String],
    ) -> Result<String> {
        let backend = LocalBackend::new(Policy::new(path, true)?);
        backend.git_commit_selected(message, selected)
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>> {
        self.store.list_sessions()
    }

    pub fn list_sessions_for_user(&self, user_id: Option<&str>) -> Result<Vec<SessionSummary>> {
        self.store.list_sessions_for_user(user_id)
    }

    pub fn create_user(&self, name: &str) -> Result<(blora_storage::UserRecord, String)> {
        self.store.create_user(name)
    }

    pub fn user_by_token(&self, token: &str) -> Result<Option<blora_storage::UserRecord>> {
        self.store.user_by_token(token)
    }

    pub fn refresh_passport_token(
        &self,
        username: &str,
        app_token: &str,
        refresh_token: Option<&str>,
        token_expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Option<blora_storage::UserRecord>> {
        self.store
            .update_passport_tokens(username, app_token, refresh_token, token_expires_at)
    }

    pub fn upsert_passport_user(
        &self,
        username: &str,
        nickname: Option<&str>,
        avatar: Option<&str>,
        email: Option<&str>,
        app_token: Option<&str>,
        refresh_token: Option<&str>,
        token_expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<blora_storage::UserRecord> {
        self.store.upsert_passport_user(
            username,
            nickname,
            avatar,
            email,
            app_token,
            refresh_token,
            token_expires_at,
        )
    }

    pub fn user_by_passport_username(
        &self,
        username: &str,
    ) -> Result<Option<blora_storage::UserRecord>> {
        self.store.user_by_passport_username(username)
    }

    pub fn clear_passport_users(&self) -> Result<usize> {
        self.store.clear_passport_users()
    }

    pub fn list_users(&self) -> Result<Vec<blora_storage::UserRecord>> {
        self.store.list_users()
    }

    pub fn set_session_user(&self, session_id: &SessionId, user_id: &str) -> Result<()> {
        self.store.set_session_user(session_id, user_id)
    }

    pub fn session_user_id(&self, session_id: &SessionId) -> Result<Option<String>> {
        self.store.session_user_id(session_id)
    }

    /// Sessions whose id or title contains `query`, or whose conversation text
    /// matches it (full-text index), most recently updated first.
    pub fn search_sessions(&self, query: &str) -> Result<Vec<SessionSummary>> {
        self.search_sessions_for_user(query, None)
    }

    /// Search sessions visible to one user. Both text and metadata matches
    /// share the same owner scope.
    pub fn search_sessions_for_user(
        &self,
        query: &str,
        user_id: Option<&str>,
    ) -> Result<Vec<SessionSummary>> {
        let needle = query.trim().to_lowercase();
        let sessions = self.store.list_sessions_for_user(user_id)?;
        if needle.is_empty() {
            return Ok(sessions);
        }
        let matched: std::collections::HashSet<String> = self
            .store
            .search_transcripts(query, 200, None, user_id)?
            .into_iter()
            .map(|hit| hit.session_id)
            .collect();
        Ok(sessions
            .into_iter()
            .filter(|summary| {
                let hay = format!("{} {}", summary.id, summary.title.as_deref().unwrap_or(""))
                    .to_lowercase();
                hay.contains(&needle) || matched.contains(summary.id.as_str())
            })
            .collect())
    }

    pub fn list_artifacts(
        &self,
        session_id: Option<&SessionId>,
    ) -> Result<Vec<blora_storage::ArtifactRecord>> {
        self.store.list_artifacts(session_id)
    }

    pub fn read_workspace_file(&self, workspace: &std::path::Path, path: &str) -> Result<String> {
        let policy = Policy::new(workspace, true)?;
        LocalBackend::new(policy).read_file(path)
    }

    pub fn session_workspace_path(&self, session_id: &SessionId) -> Result<String> {
        self.store.session_workspace_path(session_id)
    }

    pub fn show_session(&self, session_id: &SessionId) -> Result<SessionProjection> {
        self.store.load_projection(session_id)
    }

    pub fn replay_session(&self, session_id: &SessionId) -> Result<SessionProjection> {
        self.store.load_projection(session_id)
    }

    pub fn recover_interrupted_run_requests(&self) -> Result<usize> {
        self.store.recover_interrupted_run_requests()
    }

    pub fn reserve_run_request(
        &self,
        session_id: &SessionId,
        request_id: &str,
        prompt_hash: &str,
    ) -> Result<bool> {
        self.store
            .reserve_run_request(session_id, request_id, prompt_hash)
    }

    pub fn list_run_requests(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<blora_storage::RunRequestRecord>> {
        self.store.list_run_requests(session_id)
    }

    pub fn get_run_request(
        &self,
        session_id: &SessionId,
        request_id: &str,
    ) -> Result<Option<blora_storage::RunRequestRecord>> {
        self.store.get_run_request(session_id, request_id)
    }

    pub fn finish_run_request(
        &self,
        session_id: &SessionId,
        request_id: &str,
        run_id: Option<&str>,
        status: &str,
    ) -> Result<()> {
        self.store
            .finish_run_request(session_id, request_id, run_id, status)
    }

    pub fn events(&self, session_id: &SessionId) -> Result<Vec<EventEnvelope>> {
        self.store.load_events(session_id)
    }

    pub fn events_after_limit(
        &self,
        session_id: &SessionId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<EventEnvelope>> {
        self.store.load_events_after_limit(session_id, after, limit)
    }

    pub fn fork_session(&self, source: &SessionId) -> Result<SessionId> {
        let projection = self.show_session(source)?;
        let session = projection
            .session
            .ok_or_else(|| BloraError::SessionNotFound(source.to_string()))?;
        let child = self.create_session(CreateSession {
            title: session
                .title
                .map(|title| format!("{title} (fork)"))
                .or_else(|| Some("fork".to_owned())),
            workspace_path: session.workspace_path,
            mode: session.mode,
            parent_session_id: Some(source.clone()),
        })?;
        self.emit(
            &child,
            None,
            None,
            KnownPayload::SessionForked(blora_events::SessionForked {
                source_session_id: source.clone(),
            }),
        )?;
        if projection.harness != blora_types::HarnessKind::Blora {
            self.emit(
                &child,
                None,
                None,
                KnownPayload::HarnessChanged(blora_events::HarnessChanged {
                    harness: projection.harness,
                }),
            )?;
        }
        Ok(child)
    }

    pub fn run_mock(
        &self,
        session_id: &SessionId,
        prompt: &str,
        cancel: &CancelToken,
        options: &MockRunOptions,
    ) -> Result<RunId> {
        if prompt.trim().is_empty() {
            return Err(BloraError::Other("prompt must not be empty".to_owned()));
        }
        let run_id = RunId::generate();
        let turn_id = TurnId::generate();
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunCreated(RunCreated {
                mode: Mode::Code,
                model: Some(options.model.clone()),
                permission_mode: None,
            }),
        )?;
        if cancel.is_cancelled() {
            return self.cancel_run(session_id, &run_id, &turn_id);
        }
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunStarted(RunStarted {
                model: Some(options.model.clone()),
            }),
        )?;
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::UserInput(UserInput {
                text: prompt.to_owned(),
                ..Default::default()
            }),
        )?;
        let mut assembled = String::new();
        for chunk in &options.chunks {
            if cancel.is_cancelled() {
                return self.cancel_run(session_id, &run_id, &turn_id);
            }
            assembled.push_str(chunk);
            self.emit(
                session_id,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::AssistantDelta(AssistantDelta {
                    text: chunk.clone(),
                }),
            )?;
        }
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                text: assembled,
                ..Default::default()
            }),
        )?;
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunCompleted(RunCompleted {
                summary: Some("mock completed".to_owned()),
            }),
        )?;
        Ok(run_id)
    }

    pub fn run(
        &self,
        session_id: &SessionId,
        prompt: &str,
        cancel: &CancelToken,
        options: &RunOptions,
    ) -> Result<RunId> {
        self.run_with_id(session_id, RunId::generate(), prompt, cancel, options)
    }

    /// Run with a caller-supplied id so an SDK can subscribe to this run's
    /// events before the blocking loop returns.
    pub fn run_with_id(
        &self,
        session_id: &SessionId,
        run_id: RunId,
        prompt: &str,
        cancel: &CancelToken,
        options: &RunOptions,
    ) -> Result<RunId> {
        if prompt.trim().is_empty() {
            return Err(BloraError::Other("prompt must not be empty".to_owned()));
        }
        let projection = self.store.load_projection(session_id)?;
        let session = projection
            .session
            .as_ref()
            .ok_or_else(|| BloraError::SessionNotFound(session_id.to_string()))?;
        let workspace = session.workspace_path.clone();
        if self.config.web_profile_lock && Path::new(&workspace).join(".git").exists() {
            return Err(BloraError::Policy(
                "web profile rejects workspace sessions rooted in a repository".to_owned(),
            ));
        }
        let should_generate_title = self.config.auto_title
            && self.config.features.auto_title
            && self.session_needs_title(session_id, &projection)?;
        let mode = session.mode;
        if options.worktree && !self.config.features.worktree {
            return Err(BloraError::Policy(
                "worktree execution is disabled for this agent profile".to_owned(),
            ));
        }
        let worktree = if self.config.features.worktree
            && (options.worktree || self.config.worktree_enabled())
        {
            WorktreeHandle::create(&workspace, session_id.as_str()).ok()
        } else {
            None
        };
        let exec_root = worktree
            .as_ref()
            .map(|handle| handle.path().display().to_string())
            .unwrap_or_else(|| workspace.clone());
        let _keep_worktree = worktree;
        let used = projection.input_tokens + projection.output_tokens;
        if self
            .config
            .max_tokens()
            .is_some_and(|max| max > 0 && used > max)
        {
            return Err(BloraError::Other(format!("token budget exceeded ({used})")));
        }
        let permission_mode = options
            .permission
            .or_else(|| {
                self.store
                    .get_session_setting(session_id, "permission_mode")
                    .ok()
                    .flatten()
                    .and_then(|value| PermissionMode::parse(&value))
            })
            .unwrap_or_else(|| options.permission_mode());
        let mut permission_mode = permission_mode;
        if let Some(explicit) = options.permission {
            let _ =
                self.store
                    .set_session_setting(session_id, "permission_mode", explicit.as_str());
        }
        let mut effective_options = options.clone();
        effective_options.permission = Some(permission_mode);
        let options = &effective_options;
        let policy = Policy::with_mode(&exec_root, permission_mode)?
            .with_network(self.config.network_allowed());
        let backend = LocalBackend::new(policy)
            .with_isolation(self.config.isolation)
            .with_pty_enabled(self.config.tool_services.pty_enabled);
        let requested_provider = if options.provider.trim().is_empty() {
            projection.provider.clone().unwrap_or_default()
        } else {
            options.provider.clone()
        };
        let providers = self.provider_chain(options, &requested_provider)?;
        let mut provider_index = 0;
        let model = if !options.model.trim().is_empty() {
            options.model.clone()
        } else if let Some(saved) = projection
            .model
            .as_deref()
            .filter(|model| !model.trim().is_empty())
        {
            saved.to_owned()
        } else if options.mock || providers[provider_index].name() == "mock" {
            "mock".to_owned()
        } else if providers[provider_index].name() == "blora" {
            blora_model::PASSPORT_MODEL_NAME.to_owned()
        } else {
            self.config
                .default_model()
                .unwrap_or_else(|| "gpt-4o-mini".to_owned())
        };

        // Prompt-submit hook may block or enrich the prompt before anything is logged.
        let title_prompt = projection
            .transcript
            .iter()
            .find_map(|item| match item {
                blora_session::TranscriptItem::User { text, .. } if !text.trim().is_empty() => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .unwrap_or(prompt)
            .to_owned();
        let references = self.session_reference_context(session_id, prompt)?;
        let mut prompt = prompt.to_owned();
        let submit = hooks::run_in(
            self.config.hooks_dir().as_deref(),
            hooks::USER_PROMPT_SUBMIT,
            &json!({"session_id": session_id.to_string(), "prompt": prompt}),
        );
        if !submit.absent {
            self.emit(
                session_id,
                None,
                None,
                KnownPayload::HookCompleted(HookCompleted {
                    hook: hooks::USER_PROMPT_SUBMIT.to_owned(),
                    decision: submit.decision.as_str().to_owned(),
                    reason: submit.reason.clone(),
                    degraded: submit.degraded,
                }),
            )?;
        }
        if submit.decision == HookDecision::Block {
            return Err(BloraError::Policy(format!(
                "prompt blocked by hook: {}",
                submit.reason.unwrap_or_default()
            )));
        }
        if let Some(extra) = submit.additional_context {
            prompt.push_str("\n\n<hook_context>\n");
            prompt.push_str(&extra);
            prompt.push_str("\n</hook_context>");
        }

        let turn_id = TurnId::generate();
        let wall_started = std::time::Instant::now();
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunCreated(RunCreated {
                mode,
                model: Some(model.clone()),
                permission_mode: Some(permission_mode.as_str().to_owned()),
            }),
        )?;
        if cancel.is_cancelled() {
            return self.cancel_run(session_id, &run_id, &turn_id);
        }
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunStarted(RunStarted {
                model: Some(model.clone()),
            }),
        )?;
        self.emit_referenced_input(
            session_id,
            &run_id,
            &turn_id,
            prompt.clone(),
            references,
            options.attachments.clone(),
        )?;
        if should_generate_title {
            let title = generate_session_title(
                providers[provider_index].as_ref(),
                &model,
                &title_prompt,
                cancel,
            )
            .ok()
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| derive_session_title(&title_prompt));
            if !title.is_empty() {
                self.set_session_title(session_id, title, true)?;
            }
        }
        let mut env = EnvSnapshot::capture_with_options(
            &exec_root,
            permission_mode.as_str(),
            self.config.context.git_snapshot,
        );
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::ContextSnapshotCreated(ContextSnapshotCreated {
                snapshot_id: exec_root.clone(),
            }),
        )?;

        let mcp = if self.config.features.mcp {
            crate::mcp::McpManager::load_with(
                std::path::Path::new(&exec_root),
                self.config.mcp_config_path().as_deref(),
                self.config.mcp_workspace_enabled(),
                self.config.inherit_env,
            )
        } else {
            None
        };
        let imagine = mode == Mode::Imagine;
        let mut plan_mode = permission_mode == PermissionMode::Plan;
        let mut base_tools = declared_tools(mode, options.read_only, plan_mode);
        base_tools.retain(|tool| self.tool_enabled(&tool.name));
        base_tools.extend(self.host_tool_declarations(options.read_only, plan_mode));
        let mcp_tools: Vec<ToolDeclaration> = if imagine || plan_mode || !self.config.features.mcp {
            Vec::new()
        } else {
            mcp.as_ref()
                .map(crate::mcp::McpManager::tool_declarations)
                .unwrap_or_default()
        };
        let plugins = crate::plugins::load_with(
            std::path::Path::new(&exec_root),
            self.config.plugins_workspace_enabled(),
            self.config.plugins_directory().as_deref(),
            self.config.inherit_env,
        );
        let plugin_tools: Vec<ToolDeclaration> =
            if options.read_only || imagine || plan_mode || !self.config.features.plugins {
                Vec::new()
            } else {
                plugins
                    .iter()
                    .map(crate::plugins::PluginSpec::declaration)
                    .collect()
            };
        // MCP and plugin tools are deferred until `tool_search` enables them.
        // `BLORA_TOOL_SEARCH=0` restores eager declaration for compatibility.
        let defer_external = !self.config.tool_search_eager();
        let mut tools = base_tools.clone();
        if !defer_external {
            tools.extend(mcp_tools.clone());
            tools.extend(plugin_tools.clone());
        }
        let attachments = blora_exec::AttachmentStore::new(backend.policy().workspace());
        let attachments: &dyn blora_content::AttachmentResolver = &attachments;
        let mut tool_names: Vec<String> = tools.iter().map(|tool| tool.name.clone()).collect();
        let window = self
            .config
            .context_window(blora_catalog::context_limit(&model));
        let compact_at = window * self.config.compact_pct() / 100;
        let mut last_fingerprint: Option<String> = None;
        let mut repeat_count: u32 = 0;
        let mut continuations: u32 = 0;

        if imagine {
            let image = blora_imagine::ImageRequest::from_user_text(&prompt);
            let call = ToolCall {
                id: "imagine-direct".to_owned(),
                name: "generate_image".to_owned(),
                arguments: json!({
                    "prompt": image.prompt,
                    "aspect_ratio": image.aspect_ratio,
                    "n": image.count,
                })
                .to_string(),
            };
            self.dispatch_tool(
                session_id,
                &run_id,
                &turn_id,
                &backend,
                &call,
                options,
                cancel,
                mode,
                mcp.as_ref(),
                &plugins,
                &exec_root,
                None,
                false,
            )?;
            let summary = self
                .show_session(session_id)?
                .transcript
                .into_iter()
                .rev()
                .find_map(|item| match item {
                    blora_session::TranscriptItem::Tool { output, .. } => output,
                    _ => None,
                })
                .unwrap_or_else(|| "generate_image finished".to_owned());
            self.emit(
                session_id,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                    text: summary.clone(),
                    ..Default::default()
                }),
            )?;
            self.emit(
                session_id,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::RunCompleted(RunCompleted {
                    summary: Some(summary),
                }),
            )?;
            let _ = self.checkpoint(session_id, Some(&run_id), Some("imagine completed"));
            return Ok(run_id);
        }

        for turn in 0..options.max_turns {
            if cancel.is_cancelled() {
                return self.cancel_run(session_id, &run_id, &turn_id);
            }
            if wall_clock_exceeded(wall_started, self.config.max_wall_secs()) {
                self.emit(
                    session_id,
                    Some(&run_id),
                    Some(&turn_id),
                    KnownPayload::RunFailed(RunFailed {
                        error: "wall-clock budget exceeded".to_owned(),
                    }),
                )?;
                return Err(BloraError::Other("wall-clock budget exceeded".to_owned()));
            }
            // Steering messages become real user turns at this safe point.
            for steer in self.store.take_steers(session_id)? {
                let references = self.session_reference_context(session_id, &steer)?;
                self.emit_referenced_input(
                    session_id,
                    &run_id,
                    &turn_id,
                    steer,
                    references,
                    Vec::new(),
                )?;
            }
            let current = self.show_session(session_id)?;
            env.shell_cwd = current
                .shell_cwd
                .clone()
                .filter(|cwd| !cwd.is_empty())
                .unwrap_or_else(|| ".".to_owned());
            env.plan = render_plan(&current);
            env.compactions = current.compaction_count;
            for (agent_id, role, summary) in self.pending_subagent_summaries(session_id)? {
                self.emit_referenced_input(
                    session_id,
                    &run_id,
                    &turn_id,
                    format!("[subagent-result] {role} {agent_id}\n{summary}"),
                    None,
                    Vec::new(),
                )?;
            }
            let current_permission = self
                .store
                .get_session_setting(session_id, "permission_mode")?
                .and_then(|value| PermissionMode::parse(&value))
                .unwrap_or(permission_mode);
            if current_permission != permission_mode {
                permission_mode = current_permission;
                plan_mode = permission_mode == PermissionMode::Plan;
                env.permission_mode = permission_mode.as_str().to_owned();
                base_tools = declared_tools(mode, options.read_only, plan_mode);
                base_tools.retain(|tool| self.tool_enabled(&tool.name));
                base_tools.extend(self.host_tool_declarations(options.read_only, plan_mode));
            }
            let enabled: std::collections::HashSet<String> = self
                .store
                .list_session_tools(session_id)?
                .into_iter()
                .collect();
            tools = base_tools.clone();
            if !plan_mode {
                if defer_external {
                    tools.extend(
                        mcp_tools
                            .iter()
                            .filter(|tool| enabled.contains(&tool.name))
                            .cloned(),
                    );
                    tools.extend(
                        plugin_tools
                            .iter()
                            .filter(|tool| enabled.contains(&tool.name))
                            .cloned(),
                    );
                } else {
                    tools.extend(mcp_tools.clone());
                    tools.extend(plugin_tools.clone());
                }
            }
            tool_names = tools.iter().map(|tool| tool.name.clone()).collect();
            let mut events = self.store.load_events(session_id)?;
            let mut messages = compile_messages_with_options(
                &events,
                &exec_root,
                mode.as_str(),
                &env,
                self.compile_options(),
                &tool_names,
                Some(attachments),
            )?;
            if estimate_messages(&messages) >= compact_at {
                match self.compact_with(
                    session_id,
                    Some((providers[provider_index].as_ref(), model.as_str())),
                    cancel,
                    "auto",
                ) {
                    Ok(_) => {
                        events = self.store.load_events(session_id)?;
                        messages = compile_messages_with_tools(
                            &events,
                            &exec_root,
                            mode.as_str(),
                            &env,
                            &tool_names,
                        )?;
                    }
                    Err(BloraError::Cancelled) => {
                        return self.cancel_run(session_id, &run_id, &turn_id);
                    }
                    Err(err) => tracing::warn!("auto-compaction skipped: {err}"),
                }
            }
            if continuations > 0 && messages.last().is_some_and(|m| m.role == "assistant") {
                // Ephemeral: the continuation request is not logged, so the
                // replayed transcript reads as one uninterrupted reply.
                messages.push(ChatMessage::text("user", CONTINUE_PROMPT));
            }
            self.emit(
                session_id,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::ModelRequested(ModelRequested {
                    provider: providers[provider_index].name().to_owned(),
                    model: model.clone(),
                }),
            )?;
            let request = CompletionRequest {
                model: model.clone(),
                messages,
                tools: tools.clone(),
                max_output_tokens: None,
                cache_key: Some(session_id.to_string()),
                response_format: options.output_schema.clone().map(|schema| {
                    blora_model::ResponseFormat {
                        name: "output".to_owned(),
                        schema,
                        strict: true,
                    }
                }),
                tool_choice: None,
                capabilities: blora_content::ModelCapabilities::heuristic(&model),
            };
            let (completion, streamed) = match self.call_with_retry(
                session_id,
                &run_id,
                &turn_id,
                &providers,
                &mut provider_index,
                &model,
                &request,
                cancel,
            ) {
                Ok(pair) => pair,
                Err(BloraError::Cancelled) => {
                    return self.cancel_run(session_id, &run_id, &turn_id);
                }
                Err(err) => {
                    self.emit(
                        session_id,
                        Some(&run_id),
                        Some(&turn_id),
                        KnownPayload::RunFailed(RunFailed {
                            error: err.to_string(),
                        }),
                    )?;
                    return Err(err);
                }
            };

            let assistant_text = if completion.text.is_empty() {
                streamed.clone()
            } else {
                completion.text.clone()
            };
            if !assistant_text.is_empty() && streamed.is_empty() {
                self.emit(
                    session_id,
                    Some(&run_id),
                    Some(&turn_id),
                    KnownPayload::AssistantDelta(AssistantDelta {
                        text: assistant_text.clone(),
                    }),
                )?;
            }
            if !assistant_text.is_empty() {
                self.emit(
                    session_id,
                    Some(&run_id),
                    Some(&turn_id),
                    KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                        text: assistant_text.clone(),
                        ..Default::default()
                    }),
                )?;
                let _ = self.relay_subagent_progress(session_id, &assistant_text);
            }

            self.emit(
                session_id,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::UsageRecorded(UsageRecorded {
                    input_tokens: completion.input_tokens,
                    output_tokens: completion.output_tokens,
                    cached_tokens: completion.cached_tokens,
                }),
            )?;
            self.emit(
                session_id,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::ModelResponseCompleted(ModelResponseCompleted {
                    finish_reason: Some(completion.finish_reason.clone()),
                }),
            )?;

            if completion.tool_calls.is_empty() {
                if hit_output_limit(&completion.finish_reason)
                    && continuations < MAX_LENGTH_CONTINUATIONS
                    && turn + 1 < options.max_turns
                {
                    continuations += 1;
                    continue;
                }
                self.emit(
                    session_id,
                    Some(&run_id),
                    Some(&turn_id),
                    KnownPayload::RunCompleted(RunCompleted {
                        summary: Some(format!("completed in {} model turns", turn + 1)),
                    }),
                )?;
                let _ = self.checkpoint(session_id, Some(&run_id), Some("run completed"));
                if self.config.features.memory && self.config.context.include_memory {
                    let _ = self.distill_memories(session_id);
                }
                hooks::fire_in(
                    self.config.hooks_dir().as_deref(),
                    hooks::STOP,
                    &json!({
                        "session_id": session_id.to_string(),
                        "run_id": run_id.to_string(),
                    })
                    .to_string(),
                );
                return Ok(run_id);
            }

            // Doom-loop guard across turns: identical batch repeated.
            let fingerprint = completion
                .tool_calls
                .iter()
                .map(|call| format!("{}:{}", call.name, call.arguments))
                .collect::<Vec<_>>()
                .join("|");
            if last_fingerprint.as_deref() == Some(fingerprint.as_str()) {
                repeat_count += 1;
            } else {
                repeat_count = 0;
                last_fingerprint = Some(fingerprint);
            }
            if repeat_count >= DOOM_LOOP_NUDGE * 2 {
                self.emit(
                    session_id,
                    Some(&run_id),
                    Some(&turn_id),
                    KnownPayload::RunFailed(RunFailed {
                        error: "repeated tool calls detected; aborting loop".to_owned(),
                    }),
                )?;
                return Err(BloraError::Other(
                    "repeated tool calls detected; aborting loop".to_owned(),
                ));
            }
            let nudge = repeat_count >= DOOM_LOOP_NUDGE;
            continuations = 0;

            self.dispatch_batch(
                session_id,
                &run_id,
                &turn_id,
                &backend,
                &completion.tool_calls,
                options,
                cancel,
                mode,
                mcp.as_ref(),
                &plugins,
                &exec_root,
                nudge,
            )?;
        }

        // Out of turns: ask once, without tools, for a progress report so the
        // user is not left with a bare failure.
        if !cancel.is_cancelled() {
            let events = self.store.load_events(session_id)?;
            let mut messages = compile_messages_with_options(
                &events,
                &exec_root,
                mode.as_str(),
                &env,
                self.compile_options(),
                &tool_names,
                Some(attachments),
            )?;
            messages.push(ChatMessage::text("user", TURN_LIMIT_PROMPT));
            let request = CompletionRequest {
                model: model.clone(),
                messages,
                tools: Vec::new(),
                max_output_tokens: None,
                cache_key: Some(session_id.to_string()),
                response_format: options.output_schema.clone().map(|schema| {
                    blora_model::ResponseFormat {
                        name: "output".to_owned(),
                        schema,
                        strict: true,
                    }
                }),
                tool_choice: None,
                capabilities: blora_content::ModelCapabilities::heuristic(&model),
            };
            if let Ok((completion, streamed)) = self.call_with_retry(
                session_id,
                &run_id,
                &turn_id,
                &providers,
                &mut provider_index,
                &model,
                &request,
                cancel,
            ) {
                let text = if completion.text.is_empty() {
                    streamed.clone()
                } else {
                    completion.text.clone()
                };
                if !text.is_empty() && streamed.is_empty() {
                    self.emit(
                        session_id,
                        Some(&run_id),
                        Some(&turn_id),
                        KnownPayload::AssistantDelta(AssistantDelta { text: text.clone() }),
                    )?;
                }
                if !text.is_empty() {
                    self.emit(
                        session_id,
                        Some(&run_id),
                        Some(&turn_id),
                        KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                            text,
                            ..Default::default()
                        }),
                    )?;
                }
                self.emit(
                    session_id,
                    Some(&run_id),
                    Some(&turn_id),
                    KnownPayload::UsageRecorded(UsageRecorded {
                        input_tokens: completion.input_tokens,
                        output_tokens: completion.output_tokens,
                        cached_tokens: completion.cached_tokens,
                    }),
                )?;
            }
        }

        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunFailed(RunFailed {
                error: "maximum model turns reached".to_owned(),
            }),
        )?;
        Err(BloraError::Other("maximum model turns reached".to_owned()))
    }

    /// Stream one completion with per-provider retry and fallback across the
    /// provider chain. Returns the completion and the text streamed so far.
    #[allow(clippy::too_many_arguments)]
    fn call_with_retry(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        providers: &[Box<dyn Provider>],
        provider_index: &mut usize,
        model: &str,
        request: &CompletionRequest,
        cancel: &CancelToken,
    ) -> Result<(Completion, String)> {
        let max_retries = retry::max_retries();
        loop {
            let provider = providers[*provider_index].as_ref();
            let mut attempt = 0u32;
            let outcome = loop {
                let mut streamed = String::new();
                let mut reasoning = String::new();
                let result = provider.complete(request, cancel, &mut |event| match event {
                    StreamEvent::TextDelta(text) => {
                        streamed.push_str(&text);
                        self.emit(
                            session_id,
                            Some(run_id),
                            Some(turn_id),
                            KnownPayload::AssistantDelta(AssistantDelta { text }),
                        )
                    }
                    StreamEvent::ReasoningDelta(text) => {
                        if reasoning.len() < MAX_REASONING_CHARS {
                            reasoning.push_str(&text);
                        }
                        Ok(())
                    }
                    StreamEvent::ReasoningComplete => Ok(()),
                    StreamEvent::ToolCall(call) => {
                        let arguments = serde_json::from_str(&call.arguments)
                            .unwrap_or_else(|_| json!({ "raw": call.arguments }));
                        self.emit(
                            session_id,
                            Some(run_id),
                            Some(turn_id),
                            KnownPayload::ToolRequested(ToolRequested {
                                tool: call.name,
                                arguments,
                                call_id: Some(call.id),
                            }),
                        )
                    }
                });
                match result {
                    Ok(completion) => {
                        // Reasoning is kept for display and audit only; the
                        // context compiler never sends it back to a provider.
                        if !reasoning.trim().is_empty() {
                            self.emit(
                                session_id,
                                Some(run_id),
                                Some(turn_id),
                                KnownPayload::AssistantReasoning(AssistantReasoning {
                                    text: reasoning,
                                }),
                            )?;
                        }
                        break Ok((completion, streamed));
                    }
                    Err(BloraError::Cancelled) => return Err(BloraError::Cancelled),
                    Err(err) => {
                        // Partial text already streamed must not be retried into a
                        // duplicate reply; record what we had and continue cleanly.
                        if !streamed.is_empty() {
                            self.emit(
                                session_id,
                                Some(run_id),
                                Some(turn_id),
                                KnownPayload::AssistantMessageCompleted(
                                    AssistantMessageCompleted {
                                        text: format!("{streamed}\n[stream interrupted]"),
                                        ..Default::default()
                                    },
                                ),
                            )?;
                        }
                        let class = retry::classify(&err);
                        if class == RetryClass::Fatal || attempt >= max_retries {
                            break Err((err, class));
                        }
                        let delay = retry::backoff_delay(attempt, retry::retry_after_secs(&err));
                        attempt += 1;
                        self.emit(
                            session_id,
                            Some(run_id),
                            Some(turn_id),
                            KnownPayload::RetryStarted(RetryStarted {
                                attempt,
                                reason: format!("{err} (waiting {}ms)", delay.as_millis()),
                            }),
                        )?;
                        if sleep_cancellable(delay, cancel) {
                            return Err(BloraError::Cancelled);
                        }
                    }
                }
            };
            match outcome {
                Ok(pair) => return Ok(pair),
                Err((err, _)) => {
                    let auth_failure = matches!(retry::http_status(&err), Some(401 | 403));
                    if auth_failure || *provider_index + 1 >= providers.len() {
                        return Err(err);
                    }
                    *provider_index += 1;
                    self.emit(
                        session_id,
                        Some(run_id),
                        Some(turn_id),
                        KnownPayload::ProviderChanged(ProviderChanged {
                            provider: providers[*provider_index].name().to_owned(),
                            model: model.to_owned(),
                        }),
                    )?;
                }
            }
        }
    }

    fn session_permission_mode(
        &self,
        session_id: &SessionId,
        fallback: PermissionMode,
    ) -> Result<PermissionMode> {
        Ok(self
            .store
            .get_session_setting(session_id, "permission_mode")?
            .and_then(|value| PermissionMode::parse(&value))
            .unwrap_or(fallback))
    }

    fn backend_for_permission(
        &self,
        session_id: &SessionId,
        backend: &LocalBackend,
    ) -> Result<LocalBackend> {
        let mode = self.session_permission_mode(session_id, backend.policy().mode())?;
        Ok(
            LocalBackend::new(Policy::with_mode(backend.policy().workspace(), mode)?)
                .with_isolation(backend.isolation()),
        )
    }

    fn worktree_session(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        action: &str,
        arguments: &Value,
        backend: &LocalBackend,
    ) -> Result<String> {
        let cwd = if action == "exit" {
            ".".to_owned()
        } else {
            let path = arguments
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| BloraError::Other("worktree enter needs path".to_owned()))?;
            let resolved = backend.policy().resolve(path)?;
            if !resolved.is_dir() {
                return Err(BloraError::Other(format!(
                    "worktree enter target is not a directory: {path}"
                )));
            }
            resolved
                .strip_prefix(backend.policy().workspace())
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .map_err(|_| BloraError::Policy("worktree escapes workspace".to_owned()))?
        };
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::SessionCwdChanged(SessionCwdChanged { cwd: cwd.clone() }),
        )?;
        Ok(if action == "exit" {
            "exited worktree; shell cwd is the workspace root".to_owned()
        } else {
            format!("entered worktree; shell cwd is {cwd}")
        })
    }

    fn execute_code_tool(
        &self,
        session_id: &SessionId,
        _run_id: &RunId,
        _turn_id: &TurnId,
        arguments: &Value,
        backend: &LocalBackend,
        _options: &RunOptions,
    ) -> Result<String> {
        backend
            .policy()
            .require(backend.policy().code_exec(), "execute_code")?;
        let language = arguments
            .get("language")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("execute_code needs language".to_owned()))?;
        let code = arguments
            .get("code")
            .and_then(Value::as_str)
            .filter(|code| !code.trim().is_empty())
            .ok_or_else(|| BloraError::Other("execute_code needs code".to_owned()))?;
        let timeout = arguments
            .get("timeout_seconds")
            .and_then(Value::as_u64)
            .map_or(60, |value| value.clamp(1, 600));
        let request = blora_ptc::PtcRequest {
            language: language.to_owned(),
            code: code.to_owned(),
            timeout: std::time::Duration::from_secs(timeout),
            max_tool_calls: arguments
                .get("max_tool_calls")
                .and_then(Value::as_u64)
                .map_or(50, |value| value.clamp(1, 200) as usize),
        };
        let output = blora_ptc::run(&request, backend.policy().workspace(), |tool, args| {
            ToolRegistry::execute_outcome_with_services(
                backend,
                session_id.as_str(),
                tool,
                args,
                &self.config.tool_services,
            )
            .map(|outcome| outcome.as_text())
        })?;
        let mut out = String::new();
        if !output.stdout.is_empty() {
            out.push_str("stdout:\n");
            out.push_str(&output.stdout);
            out.push('\n');
        }
        if !output.stderr.is_empty() {
            out.push_str("stderr:\n");
            out.push_str(&output.stderr);
            out.push('\n');
        }
        if !output.logs.is_empty() {
            out.push_str("logs:\n");
            out.push_str(&output.logs.join("\n"));
            out.push('\n');
        }
        if let Some(value) = output.value {
            out.push_str("result: ");
            out.push_str(
                &serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
            );
            out.push('\n');
        }
        if out.is_empty() {
            out.push_str("execute_code finished without output");
        }
        Ok(out)
    }

    fn structured_output_tool(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        options: &RunOptions,
    ) -> Result<String> {
        let schema = arguments
            .get("schema")
            .cloned()
            .or_else(|| options.output_schema.clone())
            .ok_or_else(|| BloraError::Other("structured_output needs a schema".to_owned()))?;
        let value = arguments
            .get("data")
            .cloned()
            .ok_or_else(|| BloraError::Other("structured_output needs data".to_owned()))?;
        validate_json(&schema, &value)?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::StructuredOutput(StructuredOutput { schema, value }),
        )?;
        Ok("structured output recorded".to_owned())
    }

    fn artifact_tool(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        backend: &LocalBackend,
    ) -> Result<String> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| BloraError::Other("artifact needs action".to_owned()))?;
        let id = arguments
            .get("id")
            .and_then(Value::as_str)
            .map(ArtifactId::parse)
            .transpose()?;
        match action {
            "create" => {
                let kind = arguments
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("text");
                let content = match arguments.get("content").and_then(Value::as_str) {
                    Some(content) => content.to_owned(),
                    None => {
                        let path =
                            arguments
                                .get("path")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    BloraError::Other(
                                        "artifact create needs content or path".to_owned(),
                                    )
                                })?;
                        backend.read_file(path)?
                    }
                };
                let artifact_id = ArtifactId::generate();
                let relative = format!(
                    ".blora/artifacts/{}/{}.{}",
                    session_id.as_str(),
                    artifact_id.as_str(),
                    artifact_ext(kind)
                );
                backend.write_file(&relative, &content)?;
                let now = chrono::Utc::now();
                let title = arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let mime = arguments
                    .get("mime")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some(artifact_mime(kind).to_owned()));
                let metadata = arguments.get("metadata").map(Value::to_string);
                let record = ArtifactRecord {
                    id: artifact_id.clone(),
                    session_id: session_id.clone(),
                    kind: kind.to_owned(),
                    path: Some(relative.clone()),
                    content: (content.len() <= 1_048_576).then_some(content.clone()),
                    title,
                    mime,
                    size: Some(content.len() as u64),
                    sha256: None,
                    updated_at: now,
                    deleted_at: None,
                    version: 1,
                    metadata,
                    created_at: now,
                };
                self.store.insert_artifact_record(&record)?;
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::ArtifactCreated(ArtifactCreated {
                        artifact_id: artifact_id.clone(),
                        kind: kind.to_owned(),
                        path: relative.clone(),
                    }),
                )?;
                Ok(format!("created artifact {artifact_id} at {relative}"))
            }
            "read" => {
                let id =
                    id.ok_or_else(|| BloraError::Other("artifact read needs id".to_owned()))?;
                let record = self
                    .store
                    .get_artifact(&id)?
                    .filter(|record| record.deleted_at.is_none())
                    .ok_or_else(|| BloraError::Other("artifact not found".to_owned()))?;
                if let Some(content) = record.content {
                    Ok(content)
                } else if let Some(path) = record.path {
                    backend.read_file(&path)
                } else {
                    Err(BloraError::Other("artifact has no content".to_owned()))
                }
            }
            "update" => {
                let id =
                    id.ok_or_else(|| BloraError::Other("artifact update needs id".to_owned()))?;
                let record = self
                    .store
                    .get_artifact(&id)?
                    .filter(|record| record.deleted_at.is_none())
                    .ok_or_else(|| BloraError::Other("artifact not found".to_owned()))?;
                let content = arguments.get("content").and_then(Value::as_str);
                if let Some(content) = content {
                    let path = record.path.clone().unwrap_or_else(|| {
                        format!(
                            ".blora/artifacts/{}/{}.txt",
                            session_id.as_str(),
                            id.as_str()
                        )
                    });
                    backend.write_file(&path, content)?;
                }
                let title = arguments.get("title").and_then(Value::as_str);
                let mime = arguments.get("mime").and_then(Value::as_str);
                let metadata = arguments.get("metadata").map(Value::to_string);
                let changed = self.store.update_artifact(
                    &id,
                    title,
                    content,
                    None,
                    mime,
                    content.map(|content| content.len() as u64),
                    None,
                    metadata.as_deref(),
                )?;
                if !changed {
                    return Err(BloraError::Other("artifact not found".to_owned()));
                }
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::ArtifactUpdated(ArtifactUpdated {
                        artifact_id: id,
                        version: record.version + 1,
                    }),
                )?;
                Ok("artifact updated".to_owned())
            }
            "delete" => {
                let id =
                    id.ok_or_else(|| BloraError::Other("artifact delete needs id".to_owned()))?;
                if !self.store.delete_artifact(&id)? {
                    return Err(BloraError::Other("artifact not found".to_owned()));
                }
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::ArtifactDeleted(ArtifactDeleted { artifact_id: id }),
                )?;
                Ok("artifact deleted".to_owned())
            }
            "present" => {
                let id =
                    id.ok_or_else(|| BloraError::Other("artifact present needs id".to_owned()))?;
                let record = self
                    .store
                    .get_artifact(&id)?
                    .filter(|record| record.deleted_at.is_none())
                    .ok_or_else(|| BloraError::Other("artifact not found".to_owned()))?;
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::ArtifactPresented(ArtifactPresented { artifact_id: id }),
                )?;
                Ok(record.path.map_or_else(
                    || "artifact presented".to_owned(),
                    |path| format!("artifact at {path}"),
                ))
            }
            "list" => {
                let artifacts = self.store.list_artifacts(Some(session_id))?;
                if artifacts.is_empty() {
                    return Ok("(no artifacts)".to_owned());
                }
                Ok(artifacts
                    .iter()
                    .map(|record| {
                        format!(
                            "{}  {}  v{}  {}  {}",
                            record.id,
                            record.kind,
                            record.version,
                            record.title.as_deref().unwrap_or(""),
                            record.path.as_deref().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            other => Err(BloraError::Other(format!(
                "unknown artifact action: {other}"
            ))),
        }
    }

    fn enter_plan_mode(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        options: &RunOptions,
    ) -> Result<String> {
        let current = self.session_permission_mode(session_id, options.permission_mode())?;
        if current == PermissionMode::Plan {
            return Ok("already in plan mode; only .blora/plan.md is writable".to_owned());
        }
        self.store
            .set_session_setting(session_id, "permission.before_plan", current.as_str())?;
        self.store.set_session_setting(
            session_id,
            "permission_mode",
            PermissionMode::Plan.as_str(),
        )?;
        let reason = arguments.get("reason").and_then(Value::as_str);
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PermissionChanged(PermissionChanged {
                from: Some(current.as_str().to_owned()),
                to: PermissionMode::Plan.as_str().to_owned(),
                source: Some("tool".to_owned()),
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PlanModeChanged(PlanModeChanged {
                entered: true,
                reason: reason.map(str::to_owned),
            }),
        )?;
        Ok(format!(
            "plan mode entered. Research only; write the plan to .blora/plan.md, then call exit_plan_mode.{}",
            reason
                .map(|reason| format!(" Reason: {reason}"))
                .unwrap_or_default()
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn exit_plan_mode(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        backend: &LocalBackend,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<String> {
        if self.session_permission_mode(session_id, options.permission_mode())?
            != PermissionMode::Plan
        {
            return Err(BloraError::Other(
                "exit_plan_mode is only available in plan mode".to_owned(),
            ));
        }
        let plan = arguments
            .get("plan")
            .and_then(Value::as_str)
            .filter(|plan| !plan.trim().is_empty())
            .ok_or_else(|| BloraError::Other("exit_plan_mode needs a plan".to_owned()))?;
        let approve = arguments
            .get("approve")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if options.interactive && !approve {
            let summary = "leave plan mode and write .blora/plan.md";
            if !self.await_approval(
                session_id,
                run_id,
                turn_id,
                "exit_plan_mode",
                summary,
                cancel,
            )? {
                return Err(BloraError::Policy("plan not approved".to_owned()));
            }
        } else if !approve {
            return Err(BloraError::Other(
                "non-interactive exit_plan_mode requires approve=true".to_owned(),
            ));
        }
        let plan: String = plan.chars().take(200_000).collect();
        backend.write_file(".blora/plan.md", &plan)?;
        let restore = self
            .store
            .get_session_setting(session_id, "permission.before_plan")?
            .and_then(|value| PermissionMode::parse(&value))
            .unwrap_or(PermissionMode::Ask);
        self.store
            .set_session_setting(session_id, "permission_mode", restore.as_str())?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PermissionChanged(PermissionChanged {
                from: Some(PermissionMode::Plan.as_str().to_owned()),
                to: restore.as_str().to_owned(),
                source: Some("tool".to_owned()),
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PlanModeChanged(PlanModeChanged {
                entered: false,
                reason: None,
            }),
        )?;
        Ok(format!(
            "exited plan mode; restored {}; plan saved to .blora/plan.md",
            restore.as_str()
        ))
    }

    /// Search deferred tools and enable matches for the next model turn.
    #[allow(clippy::too_many_arguments)]
    fn tool_search(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        mode: Mode,
        options: &RunOptions,
        mcp: Option<&crate::mcp::McpManager>,
        plugins: &[crate::plugins::PluginSpec],
    ) -> Result<String> {
        let mcp_tools = mcp
            .map(crate::mcp::McpManager::tool_declarations)
            .unwrap_or_default();
        let plan_mode = options.permission_mode() == PermissionMode::Plan;
        let mut entries: Vec<_> =
            catalog::entries(mode, options.read_only || plan_mode, &mcp_tools, plugins)
                .into_iter()
                .filter(|entry| self.tool_enabled(&entry.name))
                .collect();
        for declaration in self.host_tool_declarations(options.read_only || plan_mode, plan_mode) {
            let read_only = self
                .custom_tools
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_read_only(&declaration.name);
            entries.push(catalog::ToolEntry {
                name: declaration.name.clone(),
                description: declaration.description.clone(),
                source: catalog::ToolSource::Host,
                read_only,
                declaration,
            });
        }
        let query = arguments.get("query").and_then(Value::as_str);
        let select = arguments
            .get("select")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let source = arguments.get("source").and_then(Value::as_str);
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(20, |value| value as usize);
        let matches = catalog::search(&entries, query, &select, source, limit);
        for entry in &matches {
            self.store
                .enable_session_tool(session_id, &entry.name, entry.source.as_str())?;
        }
        if !matches.is_empty() {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::ToolDiscovered(ToolDiscovered {
                    query: query.map(str::to_owned),
                    tools: matches.iter().map(|entry| entry.name.clone()).collect(),
                    source: source.map(str::to_owned),
                }),
            )?;
        }
        Ok(format!(
            "These tools are enabled for the next turn:\n{}",
            catalog::format_matches(&matches)
        ))
    }

    /// Execute a batch of tool calls. Read-only batches run concurrently; the
    /// results are still recorded in call order so replay is deterministic.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_batch(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        backend: &LocalBackend,
        calls: &[ToolCall],
        options: &RunOptions,
        cancel: &CancelToken,
        mode: Mode,
        mcp: Option<&crate::mcp::McpManager>,
        plugins: &[crate::plugins::PluginSpec],
        workspace: &str,
        nudge: bool,
    ) -> Result<()> {
        // Read-only batches run concurrently unless hooks are installed, because a
        // tool-before hook must be able to veto before anything executes.
        let all_read_only = calls.len() > 1
            && self.config.hooks_dir().is_none()
            && calls.iter().all(|call| {
                self.host_tool(&call.name).is_none()
                    && self.tool_enabled(&call.name)
                    && ToolRegistry::is_read_only(&call.name)
            });
        // Only independent child launches may run ahead of call-order recording.
        let child_batch = calls.len() > 1
            && !cancel.is_cancelled()
            && !options.read_only
            && mode != Mode::Imagine
            && self.config.hooks_dir().is_none()
            && calls
                .iter()
                .all(|call| self.host_tool(&call.name).is_none() && self.tool_enabled(&call.name));
        let parallel_delegates = child_batch && calls.iter().all(|call| call.name == "delegate");
        let parallel_subagents = child_batch
            && mode == Mode::Agent
            && calls.iter().all(|call| {
                call.name == "subagent"
                    && parse_tool_arguments(&call.arguments)
                        .is_ok_and(|args| args["action"] == "spawn" && args["background"] == false)
            });
        let precomputed: Vec<Option<Result<ToolOutcome>>> = if all_read_only {
            std::thread::scope(|scope| {
                let handles: Vec<_> = calls
                    .iter()
                    .map(|call| {
                        // Tools the runtime handles itself (memory, plan) must
                        // not be precomputed by the registry.
                        if runtime_handled_tool(&call.name) {
                            return None;
                        }
                        Some(scope.spawn(move || {
                            let arguments: Value = serde_json::from_str(&call.arguments)
                                .unwrap_or_else(|_| json!({ "raw": call.arguments }));
                            if mode == Mode::Imagine && call.name != "generate_image" {
                                Err(BloraError::Other(
                                    "Imagine mode only runs generate_image".to_owned(),
                                ))
                            } else {
                                ToolRegistry::execute_outcome_with_services(
                                    backend,
                                    session_id.as_str(),
                                    &call.name,
                                    &arguments,
                                    &self.config.tool_services,
                                )
                            }
                        }))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.map(|handle| {
                            handle.join().unwrap_or_else(|_| {
                                Err(BloraError::Other("tool thread panicked".to_owned()))
                            })
                        })
                    })
                    .collect()
            })
        } else if parallel_delegates || parallel_subagents {
            std::thread::scope(|scope| {
                let handles: Vec<_> = calls
                    .iter()
                    .map(|call| {
                        Some(scope.spawn(move || {
                            let arguments =
                                parse_tool_arguments(&call.arguments).map_err(BloraError::Other)?;
                            if parallel_subagents {
                                return self
                                    .subagent_tool(
                                        session_id, run_id, turn_id, &arguments, options, cancel,
                                    )
                                    .map(ToolOutcome::text);
                            }
                            let role = arguments
                                .get("role")
                                .and_then(Value::as_str)
                                .unwrap_or("worker");
                            let prompt = arguments
                                .get("prompt")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            self.spawn_subagent(session_id, role, prompt, options, cancel)
                                .map(ToolOutcome::text)
                        }))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.map(|handle| {
                            handle.join().unwrap_or_else(|_| {
                                Err(BloraError::Other("subagent thread panicked".to_owned()))
                            })
                        })
                    })
                    .collect()
            })
        } else {
            calls.iter().map(|_| None).collect()
        };
        for (index, call) in calls.iter().enumerate() {
            if cancel.is_cancelled() {
                return self.cancel_run(session_id, run_id, turn_id).map(|_| ());
            }
            let ready = precomputed[index]
                .as_ref()
                .filter(|result| !matches!(result, Err(BloraError::ApprovalRequired(_))))
                .cloned_result();
            self.dispatch_tool(
                session_id,
                run_id,
                turn_id,
                backend,
                call,
                options,
                cancel,
                mode,
                mcp,
                plugins,
                workspace,
                ready,
                nudge && index == calls.len() - 1,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_tool(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        backend: &LocalBackend,
        call: &ToolCall,
        options: &RunOptions,
        cancel: &CancelToken,
        mode: Mode,
        mcp: Option<&crate::mcp::McpManager>,
        plugins: &[crate::plugins::PluginSpec],
        workspace: &str,
        precomputed: Option<Result<ToolOutcome>>,
        nudge: bool,
    ) -> Result<()> {
        let effective_backend = self.backend_for_permission(session_id, backend)?;
        let backend = &effective_backend;
        let arguments: Value = match parse_tool_arguments(&call.arguments) {
            Ok(value) => value,
            Err(message) => {
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::ToolRequested(ToolRequested {
                        tool: call.name.clone(),
                        arguments: json!({ "raw": call.arguments }),
                        call_id: Some(call.id.clone()),
                    }),
                )?;
                return self.record_tool_failure(session_id, run_id, turn_id, call, message);
            }
        };
        if !self.tool_enabled(&call.name) {
            return self.record_tool_failure(
                session_id,
                run_id,
                turn_id,
                call,
                format!("{} is not enabled for this agent", call.name),
            );
        }
        if mode == Mode::Imagine && call.name != "generate_image" {
            return self.record_tool_failure(
                session_id,
                run_id,
                turn_id,
                call,
                "Imagine 只生成图片。请调用 generate_image，参数是 prompt、aspect_ratio 和 n。不要读取文件。".to_owned(),
            );
        }
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::ToolRequested(ToolRequested {
                tool: call.name.clone(),
                arguments: arguments.clone(),
                call_id: Some(call.id.clone()),
            }),
        )?;
        if options.read_only && !ToolRegistry::is_read_only(&call.name) {
            return self.record_tool_failure(
                session_id,
                run_id,
                turn_id,
                call,
                format!("{} blocked in read-only role", call.name),
            );
        }
        let before = hooks::run_in(
            self.config.hooks_dir().as_deref(),
            hooks::TOOL_BEFORE,
            &json!({
                "session_id": session_id.to_string(),
                "tool": call.name,
                "arguments": arguments,
            }),
        );
        if !before.absent {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::HookCompleted(HookCompleted {
                    hook: hooks::TOOL_BEFORE.to_owned(),
                    decision: before.decision.as_str().to_owned(),
                    reason: before.reason.clone(),
                    degraded: before.degraded,
                }),
            )?;
        }
        if before.decision == HookDecision::Block {
            return self.record_tool_failure(
                session_id,
                run_id,
                turn_id,
                call,
                format!(
                    "{} blocked by hook: {}",
                    call.name,
                    before.reason.unwrap_or_default()
                ),
            );
        }
        if before.decision == HookDecision::Ask && options.permission_mode() != PermissionMode::Yolo
        {
            let summary = format!("hook requested confirmation for {}", call.name);
            let allowed = options.interactive
                && self
                    .await_approval(session_id, run_id, turn_id, &call.name, &summary, cancel)?;
            if !allowed {
                return self.record_tool_failure(
                    session_id,
                    run_id,
                    turn_id,
                    call,
                    format!("{} needs confirmation (hook ask)", call.name),
                );
            }
        }
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::ToolStarted(ToolStarted {
                tool: call.name.clone(),
            }),
        )?;
        let execute = |backend: &LocalBackend| -> Result<ToolOutcome> {
            let result: Result<String> = match call.name.as_str() {
                "shell" => {
                    self.execute_shell(session_id, run_id, turn_id, backend, &arguments, cancel)
                }
                "delegate" => {
                    let prompt = arguments
                        .get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let role = arguments
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("worker");
                    self.spawn_subagent(session_id, role, prompt, options, cancel)
                }
                "handoff" => self.record_subagent_handoff(session_id, &arguments),
                "structured_output" => {
                    self.structured_output_tool(session_id, run_id, turn_id, &arguments, options)
                }
                "read_file" | "view_image" | "list_dir" | "search" | "grep" | "glob"
                    if !self.config.context.git_snapshot =>
                {
                    Err(BloraError::Policy(
                        "workspace read tools are disabled for this agent".to_owned(),
                    ))
                }
                "execute_code" => {
                    if !self.config.features.background_processes {
                        return Err(BloraError::Policy(
                            "execute_code is disabled for this agent".to_owned(),
                        ));
                    }
                    self.execute_code_tool(
                        session_id, run_id, turn_id, &arguments, backend, options,
                    )
                }
                "workflow" => self.workflow_tool(session_id, run_id, turn_id, &arguments, options),
                "goal" => self.goal_tool(session_id, run_id, turn_id, &arguments),
                "team" => self.team_tool(session_id, run_id, turn_id, &arguments, options),
                "team_task" => self.team_task_tool(session_id, run_id, turn_id, &arguments),
                "git_worktree" => {
                    let action = arguments
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("list");
                    if matches!(action, "enter" | "exit") {
                        self.worktree_session(
                            session_id, run_id, turn_id, action, &arguments, backend,
                        )
                    } else {
                        ToolRegistry::execute_outcome_with_services(
                            backend,
                            session_id.as_str(),
                            "git_worktree",
                            &arguments,
                            &self.config.tool_services,
                        )
                        .map(|outcome| outcome.as_text())
                    }
                }
                "subagent" => {
                    self.subagent_tool(session_id, run_id, turn_id, &arguments, options, cancel)
                }
                "schedule" => self.schedule_tool(session_id, run_id, turn_id, &arguments, options),
                "schedule_task" => {
                    let title = arguments
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("scheduled")
                        .to_owned();
                    let prompt = arguments
                        .get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let delay = arguments
                        .get("delay_seconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let delay_until = if delay == 0 {
                        None
                    } else {
                        Some(chrono::Utc::now() + chrono::Duration::seconds(delay as i64))
                    };
                    self.create_task(CreateTask {
                        session_id: session_id.clone(),
                        title,
                        prompt,
                        delay_until,
                        max_attempts: 3,
                        auto_approve: options.auto_approve,
                        mock: options.mock,
                        cron: arguments
                            .get("cron")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                    })
                    .map(|id| format!("queued {id}"))
                }
                "artifact" => self.artifact_tool(session_id, run_id, turn_id, &arguments, backend),
                "enter_plan_mode" => {
                    self.enter_plan_mode(session_id, run_id, turn_id, &arguments, options)
                }
                "exit_plan_mode" => self.exit_plan_mode(
                    session_id, run_id, turn_id, &arguments, backend, options, cancel,
                ),
                "mcp_list_resources" => {
                    let manager = mcp
                        .ok_or_else(|| BloraError::Other("no MCP servers configured".to_owned()))?;
                    manager.list_resources(arguments.get("server").and_then(Value::as_str))
                }
                "mcp_read_resource" => {
                    let manager = mcp
                        .ok_or_else(|| BloraError::Other("no MCP servers configured".to_owned()))?;
                    let server =
                        arguments
                            .get("server")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                BloraError::Other("mcp_read_resource needs server".to_owned())
                            })?;
                    let uri = arguments
                        .get("uri")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            BloraError::Other("mcp_read_resource needs uri".to_owned())
                        })?;
                    manager.read_resource(server, uri)
                }
                "mcp_list_prompts" => {
                    let manager = mcp
                        .ok_or_else(|| BloraError::Other("no MCP servers configured".to_owned()))?;
                    manager.list_prompts(arguments.get("server").and_then(Value::as_str))
                }
                "mcp_get_prompt" => {
                    let manager = mcp
                        .ok_or_else(|| BloraError::Other("no MCP servers configured".to_owned()))?;
                    let server =
                        arguments
                            .get("server")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                BloraError::Other("mcp_get_prompt needs server".to_owned())
                            })?;
                    let name = arguments
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| BloraError::Other("mcp_get_prompt needs name".to_owned()))?;
                    manager.get_prompt(
                        server,
                        name,
                        arguments.get("arguments").unwrap_or(&Value::Null),
                    )
                }
                name if name.starts_with("mcp__") => mcp
                    .ok_or_else(|| BloraError::Other("MCP client is not connected".to_owned()))
                    .and_then(|client| client.call(name, &arguments)),
                name if name.starts_with("plugin__") => {
                    crate::plugins::execute(backend, plugins, name, &arguments)
                }
                "remember" => {
                    if !self.config.context.include_memory {
                        Err(BloraError::Policy(
                            "memory tools are disabled for this agent".to_owned(),
                        ))
                    } else {
                        let key = arguments
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let value = arguments
                            .get("value")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if key.is_empty() {
                            Err(BloraError::Other("remember needs key".to_owned()))
                        } else {
                            self.store
                                .upsert_memory(workspace, key, value, chrono::Utc::now())?;
                            self.write_memory_file(workspace)?;
                            Ok(format!("remembered {key}"))
                        }
                    }
                }
                "recall" => {
                    if !self.config.context.include_memory {
                        Err(BloraError::Policy(
                            "memory tools are disabled for this agent".to_owned(),
                        ))
                    } else if let Some(key) = arguments.get("key").and_then(Value::as_str) {
                        Ok(self
                            .store
                            .get_memory(workspace, key)?
                            .map(|row| row.value)
                            .unwrap_or_else(|| "(missing)".to_owned()))
                    } else {
                        let rows = self.store.list_memories(workspace)?;
                        if rows.is_empty() {
                            Ok("(no memories)".to_owned())
                        } else {
                            Ok(rows
                                .into_iter()
                                .map(|row| format!("{}={}", row.key, row.value))
                                .collect::<Vec<_>>()
                                .join("\n"))
                        }
                    }
                }
                "forget" => {
                    if !self.config.context.include_memory {
                        Err(BloraError::Policy(
                            "memory tools are disabled for this agent".to_owned(),
                        ))
                    } else {
                        let key = arguments
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        self.store.delete_memory(workspace, key)?;
                        self.write_memory_file(workspace)?;
                        Ok(format!("forgot {key}"))
                    }
                }
                "ask_user" => {
                    let questions = crate::input::normalize_questions(&arguments)?;
                    self.ask_user(
                        session_id,
                        run_id,
                        turn_id,
                        &call.id,
                        questions,
                        options.can_ask || options.interactive,
                        cancel,
                    )
                }
                "skill" => {
                    if !self.config.features.skills || !self.config.context.include_skills {
                        return Err(BloraError::Policy(
                            "skill loading is disabled for this agent".to_owned(),
                        ));
                    }
                    ToolRegistry::execute_outcome_with_services(
                        backend,
                        session_id.as_str(),
                        &call.name,
                        &arguments,
                        &self.config.tool_services,
                    )
                    .map(|outcome| outcome.as_text())
                }
                "skill_manage" => {
                    if !self.config.features.skills || !self.config.context.include_skills {
                        Err(BloraError::Policy(
                            "skill management is disabled for this agent".to_owned(),
                        ))
                    } else {
                        self.manage_skill(
                            session_id,
                            run_id,
                            turn_id,
                            workspace,
                            arguments
                                .get("action")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                            arguments
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                            arguments.get("content").and_then(Value::as_str),
                            arguments
                                .get("scope")
                                .and_then(Value::as_str)
                                .unwrap_or("workspace"),
                        )
                    }
                }
                "session_search" => self.session_search_text(
                    session_id,
                    arguments
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    arguments
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map_or(8, |n| n as usize),
                ),
                "tool_search" => self.tool_search(
                    session_id, run_id, turn_id, &arguments, mode, options, mcp, plugins,
                ),
                "update_plan" => {
                    let steps: Vec<PlanStep> = arguments
                        .get("steps")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|err| BloraError::Other(format!("update_plan steps: {err}")))?
                        .unwrap_or_default();
                    let steps: Vec<PlanStep> = steps
                        .into_iter()
                        .filter(|step| !step.title.trim().is_empty())
                        .take(40)
                        .map(|step| PlanStep {
                            title: step.title.trim().chars().take(200).collect(),
                            status: match step.status.as_str() {
                                "done" | "completed" => "done".to_owned(),
                                "in_progress" | "active" => "in_progress".to_owned(),
                                _ => "pending".to_owned(),
                            },
                        })
                        .collect();
                    if steps.is_empty() {
                        return Err(BloraError::Other(
                            "update_plan needs at least one step".to_owned(),
                        ));
                    }
                    let done = steps.iter().filter(|s| s.status == "done").count();
                    let total = steps.len();
                    let note = arguments
                        .get("note")
                        .and_then(Value::as_str)
                        .map(|n| n.trim().chars().take(300).collect::<String>())
                        .filter(|n| !n.is_empty());
                    self.emit(
                        session_id,
                        Some(run_id),
                        Some(turn_id),
                        KnownPayload::PlanUpdated(PlanUpdated { steps, note }),
                    )?;
                    Ok(format!("plan recorded ({done}/{total} done)"))
                }
                _ => {
                    return ToolRegistry::execute_outcome_with_services(
                        backend,
                        session_id.as_str(),
                        &call.name,
                        &arguments,
                        &self.config.tool_services,
                    );
                }
            };
            result.map(ToolOutcome::text)
        };
        let first = if let Some(host) = self.host_tool(&call.name) {
            let mut allowed = true;
            if host.requires_approval() && options.permission_mode() != PermissionMode::Yolo {
                if !options.interactive {
                    return self.record_tool_failure(
                        session_id,
                        run_id,
                        turn_id,
                        call,
                        format!("{} requires approval", call.name),
                    );
                }
                let summary = format!("{} requires approval", call.name);
                allowed =
                    self.await_approval(session_id, run_id, turn_id, &call.name, &summary, cancel)?;
            }
            if allowed {
                let context = KernelToolContext {
                    session_id: session_id.clone(),
                    run_id: run_id.clone(),
                    call_id: call.id.clone(),
                    workspace: Some(std::path::PathBuf::from(workspace)),
                    cancel: cancel.clone(),
                };
                host.call(&context, arguments.clone())
                    .map_err(|error| BloraError::Other(format!("{}: {}", call.name, error.message)))
            } else {
                Err(BloraError::Policy(format!(
                    "{} was denied by the host",
                    call.name
                )))
            }
        } else {
            match precomputed {
                Some(result) => result,
                None => execute(backend),
            }
        };
        let intercepted = match first {
            Err(BloraError::ApprovalRequired(summary)) if options.interactive => {
                if self.await_approval(session_id, run_id, turn_id, &call.name, &summary, cancel)? {
                    let granted = LocalBackend::new(backend.policy().granting())
                        .with_isolation(backend.isolation());
                    execute(&granted)
                } else {
                    Err(BloraError::Policy(summary))
                }
            }
            other => other,
        };
        let after = hooks::run_in(
            self.config.hooks_dir().as_deref(),
            hooks::TOOL_AFTER,
            &json!({
                "session_id": session_id.to_string(),
                "tool": call.name,
                "arguments": arguments,
                "ok": intercepted.is_ok(),
                "output": intercepted.as_ref().ok().map(|t| blora_context::head_tail(&t.as_text(), 4_000)),
            }),
        );
        match intercepted {
            Ok(outcome) => {
                let mut text = outcome.as_text();
                let attachments = outcome.attachments();
                let metadata = serde_json::to_value(&outcome.metadata).unwrap_or(Value::Null);
                if let Some(extra) = after.additional_context {
                    text.push_str("\n\n<hook_context>\n");
                    text.push_str(&extra);
                    text.push_str("\n</hook_context>");
                }
                if nudge {
                    text.push_str(
                        "\n\n<system-reminder>You have issued the same tool call several times in a row. Change approach or finish with a final answer.</system-reminder>",
                    );
                }
                let limit = self
                    .config
                    .limits
                    .max_tool_result_chars
                    .unwrap_or(MAX_TOOL_RESULT_CHARS);
                let truncated = text.chars().count() > limit;
                let recorded = if truncated {
                    let mut cut = blora_context::head_tail(&text, limit);
                    if self.config.tool_services.persist_tool_output {
                        if let Some(saved) = spill_tool_output(workspace, &call.id, &text) {
                            cut.push_str(&format!(
                                "\n\n[full output saved to {saved}; page through it with read_file offset/limit]"
                            ));
                        }
                    }
                    cut
                } else {
                    text
                };
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::ToolOutput(ToolOutput {
                        text: recorded,
                        call_id: Some(call.id.clone()),
                        truncated,
                        attachments,
                        metadata,
                    }),
                )?;
                self.emit(
                    session_id,
                    Some(run_id),
                    Some(turn_id),
                    KnownPayload::ToolCompleted(ToolCompleted {
                        tool: call.name.clone(),
                        ok: true,
                    }),
                )?;
                Ok(())
            }
            Err(BloraError::ApprovalRequired(summary)) => {
                let message = format!(
                    "approval required for {summary}. Rerun with --permission bypassPermissions or acceptEdits, or approve interactively."
                );
                self.record_tool_failure(session_id, run_id, turn_id, call, message)?;
                if !options.interactive {
                    Err(BloraError::ApprovalRequired(summary))
                } else {
                    Ok(())
                }
            }
            Err(err) => self.record_tool_failure(
                session_id,
                run_id,
                turn_id,
                call,
                format!("tool error: {err}"),
            ),
        }
    }

    fn record_tool_failure(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        call: &ToolCall,
        message: String,
    ) -> Result<()> {
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::ToolFailed(ToolFailed {
                tool: call.name.clone(),
                error: message.clone(),
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::ToolOutput(ToolOutput {
                text: message,
                call_id: Some(call.id.clone()),
                truncated: false,
                ..Default::default()
            }),
        )
    }

    pub(crate) fn cancel_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
    ) -> Result<RunId> {
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::RunCancelRequested(RunCancelRequested {
                reason: Some("user".to_owned()),
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::RunCancelled(RunCancelled {
                reason: Some("user".to_owned()),
            }),
        )?;
        Err(BloraError::Cancelled)
    }

    /// Append a canonical event for an existing session and notify
    /// subscribers. For integrations that import or replay events; regular
    /// runs append their own events.
    pub fn append_event(
        &self,
        session_id: &SessionId,
        run_id: Option<&RunId>,
        payload: KnownPayload,
    ) -> Result<()> {
        self.emit(session_id, run_id, None, payload)
    }

    pub(crate) fn emit(
        &self,
        session_id: &SessionId,
        run_id: Option<&RunId>,
        turn_id: Option<&TurnId>,
        payload: KnownPayload,
    ) -> Result<()> {
        let mut event = NewEvent::new(session_id.clone(), payload);
        if let Some(run_id) = run_id {
            event = event.with_run(run_id.clone());
        }
        if let Some(turn_id) = turn_id {
            event = event.with_turn(turn_id.clone());
        }
        let stored = self.store.append(event)?;
        self.notify(&stored);
        #[cfg(test)]
        if std::env::var("BLORA_TEST_KILL_AFTER_EVENT").as_deref() == Ok(stored.event_type.as_str())
        {
            if let Some(path) = std::env::var_os("BLORA_TEST_KILL_READY_FILE") {
                let _ = std::fs::write(path, b"ready");
            }
            loop {
                std::thread::park();
            }
        }
        Ok(())
    }

    fn execute_shell(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        backend: &LocalBackend,
        arguments: &Value,
        cancel: &CancelToken,
    ) -> Result<String> {
        let command = arguments
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        if command.is_empty() {
            return Err(BloraError::Other("missing string field command".to_owned()));
        }
        let previous = self
            .show_session(session_id)?
            .shell_cwd
            .filter(|cwd| !cwd.is_empty())
            .unwrap_or_else(|| ".".to_owned());
        let requested = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
            .unwrap_or(previous.as_str());
        let effective = backend.normalize_cwd(requested)?;
        let kind = if arguments
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            ShellKind::Background
        } else if arguments
            .get("pty")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || std::env::var("BLORA_PTY").ok().as_deref() == Some("1")
        {
            ShellKind::Pty
        } else {
            let timeout = arguments
                .get("timeout_seconds")
                .and_then(Value::as_u64)
                .map(|secs| std::time::Duration::from_secs(secs.clamp(1, 600)));
            ShellKind::Foreground(timeout)
        };
        let output = backend.shell_prepared_cancellable(command, &effective, kind, cancel)?;
        let next = backend.normalize_cwd(&shell_cwd_after(&effective, command, output.success))?;
        if next != previous {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::SessionCwdChanged(SessionCwdChanged { cwd: next.clone() }),
            )?;
        }
        let mut text = output.text;
        text.push_str(&format!("\n[cwd {next}]"));
        Ok(text)
    }
}

pub(super) trait ClonedResult {
    fn cloned_result(self) -> Option<Result<ToolOutcome>>;
}

/// Tools whose execution lives in `dispatch_tool` (they touch the store or emit
/// events) rather than in `ToolRegistry::execute`.

#[cfg(test)]
#[path = "coordinator/tests.rs"]
mod tests;
