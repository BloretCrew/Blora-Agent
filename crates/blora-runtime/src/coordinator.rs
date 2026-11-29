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
use crate::hooks::{self, HookDecision};
use crate::host_tools::{HostToolRegistry, KernelTool, KernelToolContext};

/// Tool results larger than this are head/tail truncated before entering the log.
const MAX_TOOL_RESULT_CHARS: usize = 24_000;
/// Identical tool calls in a row: nudge at this count, abort at twice this count.
const DOOM_LOOP_NUDGE: u32 = 3;
/// Default model turns per run. Each turn is one model call plus its tool batch.
pub const DEFAULT_MAX_TURNS: u32 = 40;
/// Automatic continuations when a reply stops at the output-token limit.
const MAX_LENGTH_CONTINUATIONS: u32 = 2;
/// Cap on reasoning text recorded per model call.
const MAX_REASONING_CHARS: usize = 32_000;
const CONTINUE_PROMPT: &str = "[auto-continue] Your previous reply hit the output limit. Continue exactly where it stopped, without repeating earlier text.";
const TURN_LIMIT_PROMPT: &str = "[turn-limit] This run has used its model-turn budget. Do not call any more tools. Reply to the user now with: what was completed, what is still unfinished, and the next concrete step.";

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

trait ClonedResult {
    fn cloned_result(self) -> Option<Result<ToolOutcome>>;
}

/// Tools whose execution lives in `dispatch_tool` (they touch the store or emit
/// events) rather than in `ToolRegistry::execute`.
/// Parse model-supplied tool arguments. Empty input means no arguments. A parse
/// failure becomes an explanation the model can act on.
fn parse_tool_arguments(raw: &str) -> std::result::Result<Value, String> {
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(other) => Err(format!(
            "invalid tool arguments: expected a JSON object, got {}. Call the tool again with an object matching its schema.",
            match other {
                Value::Array(_) => "an array",
                Value::String(_) => "a string",
                Value::Number(_) => "a number",
                Value::Bool(_) => "a boolean",
                _ => "null",
            }
        )),
        Err(err) => {
            let excerpt: String = raw.chars().take(300).collect();
            Err(format!(
                "invalid tool arguments: {err}. Received: {excerpt}{}\nCall the tool again with valid JSON. For long file contents, prefer several smaller apply_patch edits.",
                if raw.chars().count() > 300 { "…" } else { "" }
            ))
        }
    }
}

/// True when the provider stopped because the reply hit the output-token limit.
fn hit_output_limit(finish_reason: &str) -> bool {
    matches!(
        finish_reason.to_ascii_lowercase().as_str(),
        "length" | "max_tokens" | "max_output_tokens"
    )
}

/// Checklist text for the environment fragment, or `None` when there is no plan
/// or every step is done.
fn render_plan(projection: &SessionProjection) -> Option<String> {
    if projection.plan.is_empty() || projection.plan.iter().all(|step| step.status == "done") {
        return None;
    }
    let mut out = String::new();
    for step in &projection.plan {
        let mark = match step.status.as_str() {
            "done" => "[x]",
            "in_progress" => "[>]",
            _ => "[ ]",
        };
        out.push_str(&format!("{mark} {}\n", step.title));
    }
    if let Some(note) = &projection.plan_note {
        out.push_str(&format!("Note: {note}\n"));
    }
    Some(out)
}

struct SharedProvider(std::sync::Arc<dyn Provider>);

impl Provider for SharedProvider {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn complete(
        &self,
        request: &CompletionRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
    ) -> Result<Completion> {
        self.0.complete(request, cancel, on_event)
    }
}

fn validate_json(schema: &Value, value: &Value) -> Result<()> {
    if let Some(kind) = schema.get("type").and_then(Value::as_str) {
        validate_json_type(kind, value)?;
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            if value.get(key).is_none() {
                return Err(BloraError::Other(format!(
                    "structured output missing required field: {key}"
                )));
            }
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (key, property) in properties {
            if let Some(field) = value.get(key) {
                validate_json(property, field)?;
            }
        }
    }
    if let Some(items) = schema.get("items") {
        if let Some(array) = value.as_array() {
            for item in array {
                validate_json(items, item)?;
            }
        }
    }
    Ok(())
}

fn validate_json_type(kind: &str, value: &Value) -> Result<()> {
    let ok = match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => true,
    };
    if ok {
        Ok(())
    } else {
        Err(BloraError::Other(format!(
            "structured output field has wrong type: expected {kind}"
        )))
    }
}

fn artifact_ext(kind: &str) -> &'static str {
    match kind {
        "markdown" => "md",
        "html" => "html",
        "json" => "json",
        "csv" => "csv",
        "image" => "png",
        _ => "txt",
    }
}

fn artifact_mime(kind: &str) -> &'static str {
    match kind {
        "markdown" => "text/markdown",
        "html" => "text/html",
        "json" => "application/json",
        "csv" => "text/csv",
        "image" => "image/png",
        _ => "text/plain",
    }
}

fn declared_tools(mode: Mode, read_only: bool, plan_mode: bool) -> Vec<ToolDeclaration> {
    ToolRegistry::specs_for(mode)
        .into_iter()
        .filter(|spec| {
            (!read_only || spec.read_only)
                && (!plan_mode
                    || spec.read_only
                    || matches!(spec.name, "exit_plan_mode" | "ask_user"))
        })
        .map(|spec| ToolDeclaration {
            name: spec.name.to_owned(),
            description: spec.description.to_owned(),
            parameters: spec.parameters,
        })
        .collect()
}

fn runtime_handled_tool(name: &str) -> bool {
    matches!(
        name,
        "recall"
            | "update_plan"
            | "shell"
            | "ask_user"
            | "session_search"
            | "tool_search"
            | "mcp_list_resources"
            | "mcp_read_resource"
            | "mcp_list_prompts"
            | "mcp_get_prompt"
            | "enter_plan_mode"
            | "exit_plan_mode"
            | "artifact"
            | "schedule"
            | "subagent"
            | "handoff"
            | "delegate"
            | "structured_output"
            | "goal"
            | "team"
            | "team_task"
            | "workflow"
            | "execute_code"
            | "git_worktree"
    )
}

/// Keep at most this many spilled tool outputs per workspace.
const MAX_SPILLED_OUTPUTS: usize = 50;

/// Persist an oversized tool result under `.blora/tool-output/` so the model
/// can page through it with `read_file`. Returns the workspace-relative path.
/// Best-effort: any IO failure just means the result stays truncated.
fn spill_tool_output(workspace: &str, call_id: &str, text: &str) -> Option<String> {
    let safe: String = call_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(80)
        .collect();
    if safe.is_empty() {
        return None;
    }
    let dir = std::path::Path::new(workspace).join(".blora/tool-output");
    std::fs::create_dir_all(&dir).ok()?;
    let name = format!("{safe}.txt");
    std::fs::write(dir.join(&name), text).ok()?;
    prune_spilled_outputs(&dir);
    Some(format!(".blora/tool-output/{name}"))
}

fn prune_spilled_outputs(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            meta.is_file().then(|| {
                (
                    meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                    entry.path(),
                )
            })
        })
        .collect();
    if files.len() <= MAX_SPILLED_OUTPUTS {
        return;
    }
    let excess = files.len() - MAX_SPILLED_OUTPUTS;
    files.sort();
    for (_, path) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

impl ClonedResult for Option<&Result<ToolOutcome>> {
    fn cloned_result(self) -> Option<Result<ToolOutcome>> {
        self.map(|result| match result {
            Ok(outcome) => Ok(outcome.clone()),
            Err(err) => Err(BloraError::Other(err.to_string())),
        })
    }
}

/// Sleep in small slices so a cancel request interrupts a long backoff.
/// Returns true when cancelled.
fn sleep_cancellable(total: std::time::Duration, cancel: &CancelToken) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < total {
        if cancel.is_cancelled() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    cancel.is_cancelled()
}

fn wall_clock_exceeded(started: std::time::Instant, max_secs: Option<u64>) -> bool {
    let max = max_secs.unwrap_or(900);
    max > 0 && started.elapsed().as_secs() > max
}

const SESSION_TITLE_PROMPT: &str = "You generate conversation titles. Output only one concise title on a single line, no quotes or explanation. Use the user's language. Keep it under 50 characters. Focus on the user's main goal or question. Never mention tools, summarization, or title generation. Always return a meaningful title, even for a short greeting.";

fn generate_session_title(
    provider: &dyn Provider,
    model: &str,
    prompt: &str,
    cancel: &CancelToken,
) -> Result<String> {
    let request = CompletionRequest {
        model: model.to_owned(),
        messages: vec![
            ChatMessage::text("system", SESSION_TITLE_PROMPT),
            ChatMessage::text("user", prompt),
        ],
        max_output_tokens: Some(32),
        ..CompletionRequest::default()
    };
    let mut stream = String::new();
    let completion = provider.complete(&request, cancel, &mut |event| {
        if let StreamEvent::TextDelta(text) = event {
            stream.push_str(&text);
        }
        Ok(())
    })?;
    let raw = if completion.text.trim().is_empty() {
        stream
    } else {
        completion.text
    };
    Ok(clean_generated_title(&raw))
}

fn clean_generated_title(raw: &str) -> String {
    let title = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .trim_matches(|ch: char| ch == '"' || ch == '\'' || ch == '`' || ch == '#')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_title(&title, 50)
}

pub(crate) fn derive_session_title(prompt: &str) -> String {
    let title = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .trim_start_matches(|ch: char| ch == '#' || ch == '-' || ch == '*' || ch.is_whitespace())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_title(&title, 80)
}

fn truncate_title(title: &str, max_bytes: usize) -> String {
    if title.len() <= max_bytes {
        return title.to_owned();
    }
    let mut end = max_bytes.saturating_sub("…".len());
    while !title.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    format!("{}…", title[..end].trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_events::NewEvent;
    use blora_model::MockProvider;
    use blora_session::TranscriptItem;
    use blora_storage::SqliteStore;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn cleans_model_generated_title() {
        assert_eq!(
            clean_generated_title("  \"修复登录问题\"  \n不要输出这行"),
            "修复登录问题"
        );
        assert!(clean_generated_title(&"a".repeat(60)).len() <= 50);
    }

    #[test]
    fn generates_title_with_provider() {
        let provider = MockProvider::new();
        provider.push(Completion {
            text: "修复登录问题：刷新令牌失败".to_owned(),
            ..Completion::default()
        });
        let title = generate_session_title(
            &provider,
            "mock",
            "登录后刷新令牌失败，请修复",
            &CancelToken::new(),
        )
        .unwrap();
        assert_eq!(title, "修复登录问题：刷新令牌失败");
    }

    #[test]
    fn derives_title_from_first_prompt_line() {
        assert_eq!(
            derive_session_title("# 修复登录问题\n请检查令牌"),
            "修复登录问题"
        );
        assert_eq!(derive_session_title("   "), "");
    }

    #[test]
    fn real_write_file_execution_records_output_and_completion() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let database = dir.path().join("state.sqlite");
        let runtime = Runtime::new(SqliteStore::open(&database).unwrap());
        let session_id = session(&runtime, Mode::Code, workspace.to_str().unwrap());
        runtime
            .reserve_run_request(&session_id, "real-tool-complete", "prompt-hash")
            .unwrap();
        Recorder::install(
            &runtime,
            vec![
                tool_reply(
                    "write-call-real",
                    "write_file",
                    r#"{"path":"created.txt","contents":"written by runtime"}"#,
                ),
                text_reply("File written.", "stop"),
            ],
            None,
        );
        let run_id = runtime
            .run_foreground(
                &session_id,
                "write created.txt",
                &CancelToken::new(),
                &yolo(),
            )
            .unwrap();
        runtime
            .finish_run_request(
                &session_id,
                "real-tool-complete",
                Some(run_id.as_str()),
                "succeeded",
            )
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(workspace.join("created.txt")).unwrap(),
            "written by runtime"
        );
        let projection = runtime.show_session(&session_id).unwrap();
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Tool { name, status, output, .. }
                if name == "write_file" && status == "completed" && output.is_some()
        )));
        let record = runtime
            .get_run_request(&session_id, "real-tool-complete")
            .unwrap()
            .unwrap();
        assert_eq!(record.status, "succeeded");
        assert_eq!(record.run_id.as_deref(), Some(run_id.as_str()));
    }

    #[test]
    fn restart_marks_requested_tool_interrupted_without_replaying_side_effect() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("state.sqlite");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let target = workspace.join("must-not-exist.txt");
        let session_id;
        let run_id = RunId::generate();
        {
            let runtime = Runtime::new(SqliteStore::open(&database).unwrap());
            session_id = runtime
                .create_session(CreateSession {
                    title: Some("crash-after-tool-request".to_owned()),
                    workspace_path: workspace.display().to_string(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            runtime
                .reserve_run_request(&session_id, "tool-crash-request", "prompt-hash")
                .unwrap();
            runtime
                .append_event(
                    &session_id,
                    Some(&run_id),
                    KnownPayload::RunCreated(RunCreated {
                        mode: Mode::Code,
                        model: None,
                        permission_mode: None,
                    }),
                )
                .unwrap();
            runtime
                .append_event(
                    &session_id,
                    Some(&run_id),
                    KnownPayload::ToolRequested(ToolRequested {
                        tool: "write_file".to_owned(),
                        arguments: json!({"path":target,"content":"side effect"}),
                        call_id: Some("write-call-1".to_owned()),
                    }),
                )
                .unwrap();
            assert!(!target.exists());
        }

        let recovered = Runtime::new(SqliteStore::open(&database).unwrap());
        assert_eq!(recovered.recover_interrupted_run_requests().unwrap(), 1);
        let request = recovered
            .get_run_request(&session_id, "tool-crash-request")
            .unwrap()
            .unwrap();
        assert_eq!(request.status, "interrupted");
        assert_eq!(request.run_id, None);
        let projection = recovered.show_session(&session_id).unwrap();
        assert!(projection.runs.iter().any(|run| run.id == run_id));
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Tool { name, status, .. }
                if name == "write_file" && status == "requested"
        )));
        assert!(!target.exists(), "restart must not replay write_file");
    }

    #[test]
    fn restart_after_tool_side_effect_before_completion_keeps_effect_and_never_replays() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("state.sqlite");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let target = workspace.join("effect-already-applied.txt");
        let session_id;
        let run_id = RunId::generate();
        let sequence_before_restart;
        {
            let runtime = Runtime::new(SqliteStore::open(&database).unwrap());
            session_id = runtime
                .create_session(CreateSession {
                    title: Some("crash-after-tool-effect".to_owned()),
                    workspace_path: workspace.display().to_string(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            runtime
                .reserve_run_request(&session_id, "effect-before-complete", "prompt-hash")
                .unwrap();
            runtime
                .append_event(
                    &session_id,
                    Some(&run_id),
                    KnownPayload::RunCreated(RunCreated {
                        mode: Mode::Code,
                        model: None,
                        permission_mode: None,
                    }),
                )
                .unwrap();
            runtime
                .append_event(
                    &session_id,
                    Some(&run_id),
                    KnownPayload::ToolRequested(ToolRequested {
                        tool: "write_file".to_owned(),
                        arguments: json!({"path":target,"content":"side effect"}),
                        call_id: Some("write-call-2".to_owned()),
                    }),
                )
                .unwrap();
            std::fs::write(&target, "side effect").unwrap();
            sequence_before_restart = runtime.last_sequence(&session_id).unwrap();
        }

        let recovered = Runtime::new(SqliteStore::open(&database).unwrap());
        assert_eq!(recovered.recover_interrupted_run_requests().unwrap(), 1);
        let record = recovered
            .get_run_request(&session_id, "effect-before-complete")
            .unwrap()
            .unwrap();
        assert_eq!(record.status, "interrupted");
        assert_eq!(record.run_id, None);
        let projection = recovered.show_session(&session_id).unwrap();
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Tool { name, status, .. }
                if name == "write_file" && status == "requested"
        )));
        assert_eq!(
            recovered.last_sequence(&session_id).unwrap(),
            sequence_before_restart
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "side effect");
    }

    #[cfg(unix)]
    #[test]
    fn process_crash_at_each_run_and_tool_event_is_interrupted_without_replay() {
        if std::env::var_os("BLORA_TEST_KILL_AFTER_EVENT").is_some() {
            let database = std::path::PathBuf::from(
                std::env::var_os("BLORA_TEST_CRASH_DATABASE").expect("child test database"),
            );
            let session_value =
                std::env::var("BLORA_TEST_CRASH_SESSION").expect("child test session");
            let session_id = SessionId::parse(session_value.as_str()).unwrap();
            let runtime = Runtime::new(SqliteStore::open(database).unwrap());
            Recorder::install(
                &runtime,
                vec![
                    tool_reply(
                        "process-crash-write-call",
                        "write_file",
                        r#"{"path":"process-crash.txt","contents":"written before crash"}"#,
                    ),
                    text_reply("done", "stop"),
                ],
                None,
            );
            let _ = runtime.run_foreground(
                &session_id,
                "write process-crash.txt",
                &CancelToken::new(),
                &yolo(),
            );
            panic!("test crash failpoint was not reached");
        }

        for (crash_after, expected_tool_status, side_effect_exists) in [
            ("run.created", None, false),
            ("tool.requested", Some("requested"), false),
            ("tool.started", Some("running"), false),
            ("tool.output", Some("running"), true),
            ("tool.completed", Some("completed"), true),
            ("run.completed", Some("completed"), true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let database = dir.path().join("state.sqlite");
            let workspace = dir.path().join("workspace");
            std::fs::create_dir(&workspace).unwrap();
            let target = workspace.join("process-crash.txt");
            let runtime = Runtime::new(SqliteStore::open(&database).unwrap());
            let session_id = session(&runtime, Mode::Code, workspace.to_str().unwrap());
            runtime
                .reserve_run_request(&session_id, "process-crash-request", "prompt-hash")
                .unwrap();
            drop(runtime);

            let ready = dir.path().join("kill-ready");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("coordinator::tests::process_crash_at_each_run_and_tool_event_is_interrupted_without_replay")
                .arg("--nocapture")
                .env("BLORA_TEST_KILL_AFTER_EVENT", crash_after)
                .env("BLORA_TEST_KILL_READY_FILE", &ready)
                .env("BLORA_TEST_CRASH_DATABASE", &database)
                .env("BLORA_TEST_CRASH_SESSION", session_id.as_str())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !ready.exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "child did not reach {crash_after} before timeout"
                );
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("child exited before failpoint {crash_after}: {status}");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child.kill().unwrap();
            let status = child.wait().unwrap();
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(
                status.signal(),
                Some(9),
                "child must receive SIGKILL at {crash_after}"
            );
            assert_eq!(
                target.exists(),
                side_effect_exists,
                "failpoint {crash_after}"
            );

            let recovered = Runtime::new(SqliteStore::open(&database).unwrap());
            assert_eq!(recovered.recover_interrupted_run_requests().unwrap(), 1);
            let request = recovered
                .get_run_request(&session_id, "process-crash-request")
                .unwrap()
                .unwrap();
            assert_eq!(request.status, "interrupted");
            assert_eq!(request.run_id, None);
            let projection = recovered.show_session(&session_id).unwrap();
            let tools = projection
                .transcript
                .iter()
                .filter_map(|item| match item {
                    TranscriptItem::Tool { name, status, .. } => {
                        Some((name.as_str(), status.as_str()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            match expected_tool_status {
                Some(expected) => assert!(tools.contains(&("write_file", expected)), "{tools:?}"),
                None => assert!(tools.is_empty(), "{tools:?}"),
            }
            assert_eq!(
                std::fs::read_to_string(&target).ok().as_deref(),
                side_effect_exists.then_some("written before crash")
            );
        }
    }

    #[test]
    fn restart_after_tool_output_or_completion_never_replays_the_tool() {
        for crash_after_completion in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let database = dir.path().join("state.sqlite");
            let workspace = dir.path().join("workspace");
            std::fs::create_dir(&workspace).unwrap();
            let target = workspace.join("side-effect.txt");
            let session_id;
            let run_id = RunId::generate();
            let request_id = if crash_after_completion {
                "after-tool-completed"
            } else {
                "after-tool-output"
            };
            let sequence_before_restart;
            {
                let runtime = Runtime::new(SqliteStore::open(&database).unwrap());
                session_id = runtime
                    .create_session(CreateSession {
                        title: Some("crash-after-tool-output".to_owned()),
                        workspace_path: workspace.display().to_string(),
                        mode: Mode::Code,
                        parent_session_id: None,
                    })
                    .unwrap();
                runtime
                    .reserve_run_request(&session_id, request_id, "prompt-hash")
                    .unwrap();
                runtime
                    .append_event(
                        &session_id,
                        Some(&run_id),
                        KnownPayload::RunCreated(RunCreated {
                            mode: Mode::Code,
                            model: None,
                            permission_mode: None,
                        }),
                    )
                    .unwrap();
                runtime
                    .append_event(
                        &session_id,
                        Some(&run_id),
                        KnownPayload::ToolRequested(ToolRequested {
                            tool: "write_file".to_owned(),
                            arguments: json!({"path":target,"content":"already written"}),
                            call_id: Some("write-call-output".to_owned()),
                        }),
                    )
                    .unwrap();
                std::fs::write(&target, "already written").unwrap();
                runtime
                    .append_event(
                        &session_id,
                        Some(&run_id),
                        KnownPayload::ToolOutput(ToolOutput {
                            text: "write complete".to_owned(),
                            call_id: Some("write-call-output".to_owned()),
                            truncated: false,
                            attachments: Vec::new(),
                            metadata: Value::Null,
                        }),
                    )
                    .unwrap();
                if crash_after_completion {
                    let mut event = NewEvent::new(
                        session_id.clone(),
                        KnownPayload::ToolCompleted(ToolCompleted {
                            tool: "write_file".to_owned(),
                            ok: true,
                        }),
                    )
                    .with_run(run_id.clone());
                    event
                        .metadata
                        .insert("external_call_id".to_owned(), json!("write-call-output"));
                    SqliteStore::open(&database).unwrap().append(event).unwrap();
                }
                sequence_before_restart = runtime.last_sequence(&session_id).unwrap();
            }

            let recovered = Runtime::new(SqliteStore::open(&database).unwrap());
            assert_eq!(recovered.recover_interrupted_run_requests().unwrap(), 1);
            let record = recovered
                .get_run_request(&session_id, request_id)
                .unwrap()
                .unwrap();
            assert_eq!(record.status, "interrupted");
            assert_eq!(record.run_id, None);
            assert_eq!(
                recovered.last_sequence(&session_id).unwrap(),
                sequence_before_restart
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "already written");
            let projection = recovered.show_session(&session_id).unwrap();
            assert!(projection.transcript.iter().any(|item| matches!(
                item,
                TranscriptItem::Tool { name, status, .. }
                    if name == "write_file"
                        && status == if crash_after_completion { "completed" } else { "running" }
            )));
        }
    }

    #[test]
    fn run_generates_title_for_untitled_root_session() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let id = runtime
            .create_session(CreateSession {
                title: None,
                workspace_path: ".".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime
            .run(
                &id,
                "整理 README",
                &CancelToken::new(),
                &RunOptions {
                    mock: true,
                    auto_approve: true,
                    ..RunOptions::default()
                },
            )
            .unwrap();
        let projection = runtime.show_session(&id).unwrap();
        assert_eq!(
            projection.session.unwrap().title.as_deref(),
            Some("整理 README")
        );
    }

    #[test]
    fn run_titles_sessions_with_existing_transcript_and_legacy_names() {
        for initial_title in [
            None,
            Some(""),
            Some("tui"),
            Some("web"),
            Some("侧边对话"),
            Some("Side conversation"),
        ] {
            let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
            let id = runtime
                .create_session(CreateSession {
                    title: initial_title.map(str::to_owned),
                    workspace_path: ".".to_owned(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            runtime
                .emit(
                    &id,
                    None,
                    None,
                    KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                        text: "欢迎使用 Blora".to_owned(),
                        ..Default::default()
                    }),
                )
                .unwrap();
            runtime
                .checkpoint(&id, None, Some("before first prompt"))
                .unwrap();
            runtime
                .emit(
                    &id,
                    None,
                    None,
                    KnownPayload::UserInput(UserInput {
                        text: "整理 README".to_owned(),
                        ..Default::default()
                    }),
                )
                .unwrap();
            for prompt in ["继续整理", "再检查一下"] {
                runtime
                    .run(
                        &id,
                        prompt,
                        &CancelToken::new(),
                        &RunOptions {
                            mock: true,
                            auto_approve: true,
                            ..RunOptions::default()
                        },
                    )
                    .unwrap();
            }
            assert_eq!(
                runtime
                    .show_session(&id)
                    .unwrap()
                    .session
                    .unwrap()
                    .title
                    .as_deref(),
                Some("整理 README")
            );
            assert_eq!(
                runtime.list_sessions().unwrap()[0].title.as_deref(),
                Some("整理 README")
            );
            assert_eq!(
                runtime
                    .events(&id)
                    .unwrap()
                    .iter()
                    .filter(|event| event.event_type == "session.title.changed")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn generated_titles_preserve_explicit_names_and_child_sessions() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let parent = session(&runtime, Mode::Code, ".");
        for (initial_title, explicit_title, child) in [
            (Some("自定义标题"), None, false),
            (None, Some("tui"), false),
            (Some("web"), Some("web"), false),
            (None, None, true),
        ] {
            let id = runtime
                .create_session(CreateSession {
                    title: initial_title.map(str::to_owned),
                    workspace_path: ".".to_owned(),
                    mode: Mode::Code,
                    parent_session_id: child.then(|| parent.clone()),
                })
                .unwrap();
            if let Some(title) = explicit_title {
                runtime.set_session_title(&id, title, false).unwrap();
            }
            runtime
                .run(
                    &id,
                    "整理 README",
                    &CancelToken::new(),
                    &RunOptions {
                        mock: true,
                        auto_approve: true,
                        ..RunOptions::default()
                    },
                )
                .unwrap();
            runtime.set_session_title(&id, "自动标题", true).unwrap();
            assert_eq!(
                runtime
                    .show_session(&id)
                    .unwrap()
                    .session
                    .unwrap()
                    .title
                    .as_deref(),
                explicit_title.or(initial_title)
            );
        }
    }

    fn session(runtime: &Runtime, mode: Mode, workspace: &str) -> SessionId {
        runtime
            .create_session(CreateSession {
                title: Some("t".to_owned()),
                workspace_path: workspace.to_owned(),
                mode,
                parent_session_id: None,
            })
            .unwrap()
    }

    #[test]
    fn mock_run_persists_transcript() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, "/tmp");
        runtime
            .run_mock(
                &session,
                "hello",
                &CancelToken::new(),
                &MockRunOptions::default(),
            )
            .unwrap();
        let projection = runtime.show_session(&session).unwrap();
        assert!(
            projection
                .runs
                .iter()
                .any(|run| run.status.as_str() == "completed")
        );
        assert!(projection.transcript.iter().any(
            |item| matches!(item, TranscriptItem::Assistant { text, .. } if text == "Hello, world.")
        ));
    }

    #[test]
    fn cancel_before_stream_is_idempotent() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, "/tmp");
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = runtime
            .run_mock(&session, "hello", &cancel, &MockRunOptions::default())
            .unwrap_err();
        assert!(matches!(err, BloraError::Cancelled));
        let projection = runtime.show_session(&session).unwrap();
        assert!(
            projection
                .runs
                .iter()
                .any(|run| run.status.as_str() == "cancelled")
        );
        assert!(projection.runs.iter().all(|run| run.cancel_requested));
    }

    #[test]
    fn pumps_due_background_task() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), "hi").unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, dir.path().to_str().unwrap());
        let task_id = runtime
            .create_task(CreateTask {
                session_id: session.clone(),
                title: "scan".to_owned(),
                prompt: "list files".to_owned(),
                delay_until: None,
                max_attempts: 1,
                auto_approve: true,
                mock: true,
                cron: None,
            })
            .unwrap();
        let finished = runtime.pump().unwrap();
        assert!(finished.contains(&task_id));
        assert_eq!(
            runtime.get_task(&task_id).unwrap().status.as_str(),
            "completed"
        );
    }

    #[test]
    fn cron_task_advances_and_never_double_fires() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, dir.path().to_str().unwrap());
        let task_id = runtime
            .create_task(CreateTask {
                session_id: session.clone(),
                title: "tick".to_owned(),
                prompt: "list files".to_owned(),
                delay_until: None,
                max_attempts: 1,
                auto_approve: true,
                mock: true,
                cron: Some("* * * * *".to_owned()),
            })
            .unwrap();
        assert!(runtime.pump().unwrap().contains(&task_id));
        let after = runtime.get_task(&task_id).unwrap();
        assert_eq!(after.status.as_str(), "scheduled");
        assert!(after.delay_until.unwrap() > chrono::Utc::now());
        assert_eq!(after.attempt, 0);
        // Not due again yet: a second pump must not run it.
        assert!(runtime.pump().unwrap().is_empty());
        assert!(
            runtime
                .create_task(CreateTask {
                    session_id: session,
                    title: "bad".to_owned(),
                    prompt: "x".to_owned(),
                    delay_until: None,
                    max_attempts: 1,
                    auto_approve: true,
                    mock: true,
                    cron: Some("not a cron".to_owned()),
                })
                .is_err()
        );
    }

    #[test]
    fn forks_session() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, "/tmp");
        let fork = runtime.fork_session(&session).unwrap();
        assert_ne!(fork, session);
        let projection = runtime.show_session(&fork).unwrap();
        assert_eq!(
            projection.session.unwrap().parent_session_id.as_ref(),
            Some(&session)
        );
    }

    #[test]
    fn agent_mode_spawns_code_child_with_usage_rollup() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), "hi").unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Agent, dir.path().to_str().unwrap());
        runtime
            .run(
                &session,
                "delegate a workspace listing",
                &CancelToken::new(),
                &RunOptions {
                    mock: true,
                    auto_approve: true,
                    ..RunOptions::default()
                },
            )
            .unwrap();
        let projection = runtime.show_session(&session).unwrap();
        assert!(!projection.subagents.is_empty());
        assert_eq!(projection.subagents[0].status, "completed");
        let events = runtime.events(&session).unwrap();
        let spawned = events
            .iter()
            .find(|e| e.event_type == "subagent.spawned")
            .unwrap();
        assert_eq!(spawned.payload["depth"], 1);
        let done = events
            .iter()
            .find(|e| e.event_type == "subagent.completed")
            .unwrap();
        assert!(done.payload["turns"].as_u64().unwrap() >= 1);
        assert!(
            projection.transcript.iter().any(
                |item| matches!(item, TranscriptItem::Tool { name, .. } if name == "delegate")
            )
        );
    }

    #[test]
    fn compact_uses_model_and_keeps_tail() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, "/tmp");
        for i in 0..4 {
            runtime
                .run_mock(
                    &session,
                    &format!("question {i} {}", "detail ".repeat(200)),
                    &CancelToken::new(),
                    &MockRunOptions::default(),
                )
                .unwrap();
        }
        let mock = MockProvider::new();
        let provider: &dyn Provider = &mock;
        let report = runtime
            .compact_with(
                &session,
                Some((provider, "mock")),
                &CancelToken::new(),
                "auto",
            )
            .unwrap();
        assert!(report.summary.contains("## Goal"));
        assert!(report.tokens_after < report.tokens_before);
        assert!(report.preserve_from_sequence.is_some());
        let events = runtime.events(&session).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "context.compaction.completed")
        );
        // Manual compaction without a provider still succeeds via the fallback.
        assert!(
            runtime
                .compact(&session)
                .unwrap()
                .contains("All user messages")
        );
    }

    #[test]
    fn interactive_write_waits_for_approval() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        std::thread::scope(|scope| {
            let session_for_run = session.clone();
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(120));
                let pending = runtime.pending_approvals(&session).unwrap();
                assert!(!pending.is_empty());
                runtime.resolve_approval(&pending[0].id, true).unwrap();
            });
            runtime
                .run(
                    &session_for_run,
                    "WRITE_FILE please",
                    &CancelToken::new(),
                    &RunOptions {
                        mock: true,
                        interactive: true,
                        auto_approve: false,
                        ..RunOptions::default()
                    },
                )
                .unwrap();
        });
        let written = std::fs::read_to_string(dir.path().join("ok.txt")).unwrap();
        assert_eq!(written, "ok");
    }

    #[test]
    fn tool_loop_lists_workspace_and_records_cached_usage() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello.txt"), "hi").unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        runtime
            .run(
                &session,
                "list files",
                &CancelToken::new(),
                &RunOptions {
                    mock: true,
                    auto_approve: true,
                    ..RunOptions::default()
                },
            )
            .unwrap();
        let projection = runtime.show_session(&session).unwrap();
        assert!(
            projection.transcript.iter().any(
                |item| matches!(item, TranscriptItem::Tool { name, .. } if name == "list_dir")
            )
        );
        assert!(
            projection
                .runs
                .iter()
                .any(|run| run.status.as_str() == "completed")
        );
        let events = runtime.events(&session).unwrap();
        assert!(events.iter().any(|e| e.event_type == "usage.recorded"));
        let messages = blora_context::compile_transcript(&events).unwrap();
        let ids: Vec<String> = messages
            .iter()
            .flat_map(|m| m.tool_calls.clone().unwrap_or_default())
            .map(|call| call.id)
            .collect();
        assert_eq!(ids, vec!["call_mock_list"], "tool calls are not duplicated");
    }

    #[test]
    fn foreground_runs_record_canonical_permission_names() {
        for mode in PermissionMode::ALL {
            let dir = tempfile::tempdir().unwrap();
            let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
            let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
            runtime
                .run(
                    &session,
                    "hello",
                    &CancelToken::new(),
                    &RunOptions {
                        mock: true,
                        permission: Some(mode),
                        ..RunOptions::default()
                    },
                )
                .unwrap();
            let projection = runtime.show_session(&session).unwrap();
            assert_eq!(projection.permission_mode.as_deref(), Some(mode.as_str()));
            let events = runtime.events(&session).unwrap();
            let created = events
                .iter()
                .find(|event| event.event_type == "run.created")
                .unwrap();
            assert_eq!(created.payload["permission_mode"], mode.as_str());
        }
    }

    #[test]
    fn plan_mode_blocks_workspace_writes_but_records_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        runtime
            .run(
                &session,
                "WRITE_FILE please",
                &CancelToken::new(),
                &RunOptions {
                    mock: true,
                    permission: Some(PermissionMode::Plan),
                    ..RunOptions::default()
                },
            )
            .unwrap();
        assert!(
            !dir.path().join("ok.txt").exists(),
            "plan mode must not write"
        );
        let projection = runtime.show_session(&session).unwrap();
        assert_eq!(projection.permission_mode.as_deref(), Some("plan"));
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Tool { name, status, output, .. }
                if name == "write_file"
                    && status == "failed"
                    && output.as_deref().is_some_and(|text| text.contains("plan mode"))
        )));
        let events = runtime.events(&session).unwrap();
        let created = events
            .iter()
            .find(|e| e.event_type == "run.created")
            .unwrap();
        assert_eq!(created.payload["permission_mode"], "plan");
    }

    /// Scripted provider that records every request it receives.
    struct Recorder {
        script: Mutex<std::collections::VecDeque<Completion>>,
        reasoning: Option<String>,
        requests: Mutex<Vec<CompletionRequest>>,
    }

    impl Recorder {
        fn install(
            runtime: &Runtime,
            script: Vec<Completion>,
            reasoning: Option<&str>,
        ) -> std::sync::Arc<Self> {
            let recorder = std::sync::Arc::new(Self {
                script: Mutex::new(script.into()),
                reasoning: reasoning.map(str::to_owned),
                requests: Mutex::new(Vec::new()),
            });
            *runtime.test_provider.lock().unwrap() = Some(recorder.clone());
            recorder
        }
    }

    impl Provider for Recorder {
        fn name(&self) -> &str {
            "mock"
        }

        fn complete(
            &self,
            request: &CompletionRequest,
            _cancel: &CancelToken,
            on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
        ) -> Result<Completion> {
            self.requests.lock().unwrap().push(request.clone());
            if let Some(text) = &self.reasoning {
                on_event(StreamEvent::ReasoningDelta(text.clone()))?;
                on_event(StreamEvent::ReasoningComplete)?;
            }
            let completion = self
                .script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Completion {
                    text: "done".to_owned(),
                    finish_reason: "stop".to_owned(),
                    ..Completion::default()
                });
            if !completion.text.is_empty() {
                on_event(StreamEvent::TextDelta(completion.text.clone()))?;
            }
            for call in &completion.tool_calls {
                on_event(StreamEvent::ToolCall(call.clone()))?;
            }
            Ok(completion)
        }
    }

    #[test]
    fn session_mention_reaches_provider_and_canonical_snapshot_once() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let source = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let target = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        runtime
            .emit(
                &source,
                None,
                None,
                KnownPayload::UserInput(UserInput {
                    text: "recorded-source-content".to_owned(),
                    ..Default::default()
                }),
            )
            .unwrap();
        let recorder = Recorder::install(&runtime, vec![text_reply("done", "stop")], None);
        let prompt = format!("compare @{{{source}}}");
        runtime
            .run_foreground(&target, &prompt, &CancelToken::new(), &yolo())
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let received = requests
            .iter()
            .flat_map(|request| &request.messages)
            .filter(|message| message.role == "user")
            .filter_map(|message| message.content.as_deref())
            .find(|content| content.contains("recorded-source-content"))
            .unwrap();
        assert!(received.starts_with(&prompt));
        assert_eq!(received.matches("[Session references:").count(), 1);
        let events = runtime.events(&target).unwrap();
        let stored = events
            .iter()
            .find(|event| event.event_type == "user.input")
            .unwrap();
        assert_eq!(stored.payload["text"], prompt);
        assert!(
            stored.metadata["session_reference_context"]
                .to_string()
                .contains("recorded-source-content")
        );
        let visible = runtime.replay_session(&target).unwrap();
        assert!(visible.transcript.iter().any(|item| matches!(item,
            blora_session::TranscriptItem::User { text, .. } if text == &prompt
        )));
        runtime
            .emit(
                &source,
                None,
                None,
                KnownPayload::UserInput(UserInput {
                    text: "later-source-change".to_owned(),
                    ..Default::default()
                }),
            )
            .unwrap();
        let replay = blora_context::compile_transcript(&runtime.events(&target).unwrap()).unwrap();
        assert!(
            replay
                .iter()
                .any(|message| message.content.as_deref() == Some(received))
        );
        assert!(!received.contains("later-source-change"));
    }

    #[test]
    fn queued_session_reference_keeps_visible_prompt_and_provider_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let source = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let target = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        runtime
            .emit(
                &source,
                None,
                None,
                KnownPayload::UserInput(UserInput {
                    text: "queued-reference-content".to_owned(),
                    ..Default::default()
                }),
            )
            .unwrap();
        let prompt = format!("also compare @{{{source}}}");
        runtime.queue_steer(&target, &prompt).unwrap();
        let recorder = Recorder::install(&runtime, vec![text_reply("done", "stop")], None);
        runtime
            .run_foreground(&target, "start", &CancelToken::new(), &yolo())
            .unwrap();
        let events = runtime.events(&target).unwrap();
        let queued = events
            .iter()
            .find(|event| event.payload["text"] == prompt)
            .unwrap();
        assert!(
            queued.metadata["session_reference_context"]
                .to_string()
                .contains("queued-reference-content")
        );
        assert!(
            runtime
                .replay_session(&target)
                .unwrap()
                .transcript
                .iter()
                .any(|item| matches!(item,
                    blora_session::TranscriptItem::User { text, .. } if text == &prompt
                ))
        );
        assert!(
            recorder
                .requests
                .lock()
                .unwrap()
                .iter()
                .flat_map(|request| &request.messages)
                .any(|message| message
                    .content
                    .as_deref()
                    .is_some_and(|text| text.starts_with(&prompt)
                        && text.contains("queued-reference-content")))
        );
    }

    fn text_reply(text: &str, finish: &str) -> Completion {
        Completion {
            text: text.to_owned(),
            finish_reason: finish.to_owned(),
            ..Completion::default()
        }
    }

    fn tool_reply(id: &str, name: &str, arguments: &str) -> Completion {
        Completion {
            tool_calls: vec![ToolCall {
                id: id.to_owned(),
                name: name.to_owned(),
                arguments: arguments.to_owned(),
            }],
            finish_reason: "tool_calls".to_owned(),
            ..Completion::default()
        }
    }

    fn yolo() -> RunOptions {
        RunOptions {
            auto_approve: true,
            ..RunOptions::default()
        }
    }

    #[test]
    fn synchronous_subagent_spawns_overlap_and_record_results_in_call_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        #[derive(Default)]
        struct ConcurrentChildren {
            parent_turns: AtomicUsize,
            children_started: AtomicUsize,
        }
        impl Provider for ConcurrentChildren {
            fn name(&self) -> &str {
                "mock"
            }

            fn complete(
                &self,
                request: &CompletionRequest,
                _cancel: &CancelToken,
                _on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
            ) -> Result<Completion> {
                let child = request.messages.iter().any(|message| {
                    message.role == "user"
                        && message
                            .content
                            .as_deref()
                            .is_some_and(|content| content.contains("child-batch-marker"))
                });
                if child {
                    self.children_started.fetch_add(1, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while self.children_started.load(Ordering::SeqCst) < 2 {
                        if Instant::now() >= deadline {
                            return Err(BloraError::Other("children ran sequentially".to_owned()));
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Ok(text_reply("child done", "stop"));
                }
                if self.parent_turns.fetch_add(1, Ordering::SeqCst) != 0 {
                    return Ok(text_reply("parent done", "stop"));
                }
                Ok(Completion {
                    tool_calls: ["first", "second"].map(|id| ToolCall {
                        id: id.to_owned(),
                        name: "subagent".to_owned(),
                        arguments: json!({"action":"spawn", "role":"research", "prompt":"child-batch-marker", "background":false}).to_string(),
                    }).into(),
                    finish_reason: "tool_calls".to_owned(),
                    ..Completion::default()
                })
            }
        }

        let workspace = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let parent = session(&runtime, Mode::Agent, workspace.path().to_str().unwrap());
        *runtime.test_provider.lock().unwrap() =
            Some(std::sync::Arc::new(ConcurrentChildren::default()));
        runtime
            .run_foreground(
                &parent,
                "run two independent tasks",
                &CancelToken::new(),
                &yolo(),
            )
            .unwrap();
        let agents = runtime.list_subagents(&parent).unwrap();
        assert_eq!(agents.len(), 2);
        assert!(
            agents.iter().all(|agent| agent.status == "completed"),
            "{agents:?}"
        );
        let events = runtime.events(&parent).unwrap();
        let results = events
            .iter()
            .filter(|event| {
                event.event_type == "tool.output"
                    && matches!(event.payload["call_id"].as_str(), Some("first" | "second"))
            })
            .map(|event| event.payload["call_id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results, ["first", "second"]);
    }

    #[test]
    fn cancelling_subagent_does_not_cancel_parent_run_token() {
        struct WaitCancel;
        impl Provider for WaitCancel {
            fn name(&self) -> &str {
                "mock"
            }
            fn complete(
                &self,
                _request: &CompletionRequest,
                cancel: &CancelToken,
                _on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
            ) -> Result<Completion> {
                while !cancel.is_cancelled() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(BloraError::Cancelled)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let parent = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        *runtime.test_provider.lock().unwrap() = Some(std::sync::Arc::new(WaitCancel));
        let parent_cancel = CancelToken::new();
        let child_parent = parent_cancel.clone();
        let child_session = parent.clone();
        std::thread::scope(|scope| {
            let running = scope.spawn(|| {
                runtime.spawn_subagent(&child_session, "code", "wait", &yolo(), &child_parent)
            });
            let agent = loop {
                let rows = runtime.list_subagents(&parent).unwrap();
                if let Some(agent) = rows.into_iter().find(|a| a.status == "running") {
                    break agent;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            runtime.cancel_subagent(&agent.id).unwrap();
            let report = running.join().unwrap().unwrap();
            assert!(report.contains("status=\"cancelled\""), "{report}");
        });
        assert!(!parent_cancel.is_cancelled());
        assert_eq!(
            runtime
                .get_subagent(&runtime.list_subagents(&parent).unwrap()[0].id)
                .unwrap()
                .status,
            "cancelled"
        );
    }

    #[test]
    fn cross_process_agent_cancel_is_polled_by_owner() {
        struct WaitCancel;
        impl Provider for WaitCancel {
            fn name(&self) -> &str {
                "mock"
            }
            fn complete(
                &self,
                _request: &CompletionRequest,
                cancel: &CancelToken,
                _on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
            ) -> Result<Completion> {
                while !cancel.is_cancelled() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(BloraError::Cancelled)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let owner = Runtime::new(SqliteStore::open(&path).unwrap());
        let controller = Runtime::new(SqliteStore::open(&path).unwrap());
        let parent = session(&owner, Mode::Code, dir.path().to_str().unwrap());
        *owner.test_provider.lock().unwrap() = Some(std::sync::Arc::new(WaitCancel));
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                owner.spawn_subagent(&parent, "code", "wait", &yolo(), &CancelToken::new())
            });
            let agent = loop {
                let rows = controller.list_subagents(&parent).unwrap();
                if let Some(agent) = rows.into_iter().find(|a| a.status == "running") {
                    break agent;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            controller.cancel_subagent(&agent.id).unwrap();
            let output = handle.join().unwrap().unwrap();
            assert!(output.contains("status=\"cancelled\""), "{output}");
            assert_eq!(
                controller.get_subagent(&agent.id).unwrap().status,
                "cancelled"
            );
        });
    }

    #[test]
    fn length_stop_is_continued_without_logging_the_nudge() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                text_reply("part one ", "length"),
                text_reply("part two", "stop"),
            ],
            None,
        );
        runtime
            .run(
                &session,
                "write a long answer",
                &CancelToken::new(),
                &yolo(),
            )
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let last = requests[1].messages.last().unwrap();
        assert_eq!(last.content.as_deref(), Some(CONTINUE_PROMPT));
        let events = runtime.events(&session).unwrap();
        let logged = blora_context::compile_transcript(&events).unwrap();
        assert!(
            !logged
                .iter()
                .any(|m| m.content.as_deref() == Some(CONTINUE_PROMPT)),
            "continuation nudge stays out of the event log"
        );
        assert!(
            runtime
                .show_session(&session)
                .unwrap()
                .runs
                .iter()
                .any(|run| run.status.as_str() == "completed")
        );
    }

    #[test]
    fn turn_limit_asks_for_a_tool_free_summary() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply("c1", "list_dir", "{}"),
                tool_reply("c2", "glob", r#"{"pattern":"*.rs"}"#),
                text_reply("Progress: listed files. Next: edit.", "stop"),
            ],
            None,
        );
        let options = RunOptions {
            max_turns: 2,
            ..yolo()
        };
        let err = runtime
            .run(&session, "do a big job", &CancelToken::new(), &options)
            .unwrap_err();
        assert!(err.to_string().contains("maximum model turns"));
        let requests = recorder.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].tools.is_empty(), "summary request has no tools");
        let projection = runtime.show_session(&session).unwrap();
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Assistant { text, .. } if text.contains("Progress: listed files")
        )));
    }

    #[test]
    fn malformed_tool_arguments_return_a_correctable_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "hello").unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply("bad", "read_file", r#"{"path": "a.txt""#),
                text_reply("fixed", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "read it", &CancelToken::new(), &yolo())
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let tool = requests[1]
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "tool")
            .unwrap();
        let text = tool.content.as_deref().unwrap();
        assert!(text.contains("invalid tool arguments"), "{text}");
        assert!(text.contains(r#""path": "a.txt""#));
    }

    #[test]
    fn reasoning_is_recorded_but_not_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![text_reply("answer", "stop"), text_reply("again", "stop")],
            Some("SECRET-THOUGHTS"),
        );
        runtime
            .run(&session, "think", &CancelToken::new(), &yolo())
            .unwrap();
        let events = runtime.events(&session).unwrap();
        assert!(events.iter().any(|e| e.event_type == "assistant.reasoning"));
        runtime
            .run(&session, "next", &CancelToken::new(), &yolo())
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        assert!(!requests[1].messages.iter().any(|m| {
            m.content
                .as_deref()
                .is_some_and(|c| c.contains("SECRET-THOUGHTS"))
        }));
    }

    #[test]
    fn open_plan_and_declared_tools_reach_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply(
                    "p",
                    "update_plan",
                    &json!({"steps": [
                        {"title": "inspect", "status": "done"},
                        {"title": "patch parser", "status": "in_progress"}
                    ]})
                    .to_string(),
                ),
                text_reply("ok", "stop"),
            ],
            None,
        );
        let options = RunOptions {
            read_only: true,
            ..RunOptions::default()
        };
        runtime
            .run(&session, "plan it", &CancelToken::new(), &options)
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let env = requests[1]
            .messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .find(|c| c.starts_with("<environment_context>"))
            .unwrap();
        assert!(env.contains("[>] patch parser"), "{env}");
        let context = requests[0].messages[1].content.as_deref().unwrap();
        assert!(context.contains("read_file"));
        assert!(
            !context.contains("write_file"),
            "read-only runs list only read-only tools"
        );
    }

    #[test]
    fn ask_user_waits_for_an_answer_in_interactive_runs() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = std::sync::Arc::new(Runtime::new(SqliteStore::open_in_memory().unwrap()));
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply(
                    "q1",
                    "ask_user",
                    r#"{"question":"Which database?","options":["SQLite","Postgres"]}"#,
                ),
                text_reply("Using Postgres.", "stop"),
            ],
            None,
        );
        let worker = {
            let runtime = runtime.clone();
            let session = session.clone();
            std::thread::spawn(move || {
                runtime.run(
                    &session,
                    "set up storage",
                    &CancelToken::new(),
                    &RunOptions {
                        interactive: true,
                        ..yolo()
                    },
                )
            })
        };
        let pending = loop {
            if let Some(pending) = runtime.show_session(&session).unwrap().pending_input {
                break pending;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(
            pending.options,
            vec![
                "SQLite".to_owned(),
                "Postgres".to_owned(),
                "其他".to_owned()
            ]
        );
        assert_eq!(pending.questions[0].kind, "single");
        assert!(pending.questions[0].options.last().unwrap().other);
        let projection = runtime.show_session(&session).unwrap();
        assert_eq!(
            projection.runs.last().unwrap().status,
            blora_types::RunStatus::WaitingInput
        );
        assert!(
            runtime
                .answer_input(&session, "wrong-id", Some("x".to_owned()))
                .is_err()
        );
        let answer =
            crate::format_question_answers(&pending.questions, &["Postgres".to_owned()]).unwrap();
        assert_eq!(answer, "1. Which database?：Postgres");
        runtime
            .answer_input(&session, &pending.request_id, Some(answer.clone()))
            .unwrap();
        worker.join().unwrap().unwrap();
        let requests = recorder.requests.lock().unwrap();
        let tool = requests[1]
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "tool")
            .unwrap();
        assert_eq!(
            tool.content.as_deref(),
            Some("User answered:\n1. Which database?：Postgres")
        );
        let projection = runtime.show_session(&session).unwrap();
        assert!(projection.pending_input.is_none());
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Question { answer: Some(answer), status, .. }
                if answer == "1. Which database?：Postgres" && status == "answered"
        )));
    }

    #[test]
    fn ask_user_does_not_block_non_interactive_runs() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply("q", "ask_user", r#"{"question":"Proceed?"}"#),
                text_reply("ok", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "go", &CancelToken::new(), &yolo())
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let tool = requests[1]
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "tool")
            .unwrap();
        assert_eq!(tool.content.as_deref(), Some(crate::NO_USER));
        assert!(
            runtime
                .show_session(&session)
                .unwrap()
                .pending_input
                .is_none()
        );
    }

    #[test]
    fn agent_saves_skills_and_searches_past_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_str().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let earlier = session(&runtime, Mode::Agent, workspace);
        runtime
            .emit(
                &earlier,
                None,
                None,
                KnownPayload::UserInput(UserInput {
                    text: "Draft the quarterly revenue report".to_owned(),
                    ..Default::default()
                }),
            )
            .unwrap();
        let current = session(&runtime, Mode::Agent, workspace);
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply("s", "session_search", r#"{"query":"quarterly revenue"}"#),
                tool_reply(
                    "k",
                    "skill_manage",
                    &json!({
                        "action": "create",
                        "name": "quarterly-report",
                        "content": "Build the quarterly report\n1. Pull numbers\n2. Write summary"
                    })
                    .to_string(),
                ),
                tool_reply(
                    "k2",
                    "skill_manage",
                    r#"{"action":"create","name":"quarterly-report","content":"dup"}"#,
                ),
                text_reply("Saved.", "stop"),
            ],
            None,
        );
        runtime
            .run(
                &current,
                "do it like last time",
                &CancelToken::new(),
                &yolo(),
            )
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let tools: Vec<String> = requests[3]
            .messages
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.content.clone())
            .collect();
        assert!(tools[0].contains(earlier.as_str()), "{}", tools[0]);
        assert!(tools[0].contains("quarterly revenue report"));
        assert!(tools[1].contains("skill quarterly-report created"));
        assert!(tools[2].contains("already exists"));
        let skill = dir.path().join(".blora/skills/quarterly-report.md");
        assert!(
            std::fs::read_to_string(&skill)
                .unwrap()
                .starts_with("Build the quarterly report")
        );
        let events = runtime.events(&current).unwrap();
        assert!(events.iter().any(|e| e.event_type == "skill.changed"));
        // The new skill appears in the next request's context block.
        let context = requests[3].messages[1].content.as_deref().unwrap();
        assert!(context.contains("- quarterly-report: Build the quarterly report"));
        assert!(
            context.contains("skill_manage"),
            "Agent mode offers skill_manage"
        );
    }

    #[test]
    fn code_mode_offers_web_but_not_agent_tools() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(&runtime, vec![text_reply("hi", "stop")], None);
        runtime
            .run(&session, "hello", &CancelToken::new(), &yolo())
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let names: Vec<&str> = requests[0].tools.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"apply_patch") && names.contains(&"ask_user"));
        assert!(
            names.contains(&"web_search")
                && names.contains(&"web_fetch")
                && names.contains(&"read_document")
        );
        assert!(!names.contains(&"skill_manage") && !names.contains(&"session_search"));
        assert!(
            requests[0].messages[0]
                .content
                .as_deref()
                .unwrap()
                .contains("# Mode: Code")
        );
    }

    #[test]
    fn workflow_background_runner_executes_steps() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, dir.path().to_str().unwrap());
        Recorder::install(&runtime, vec![text_reply("ok", "stop")], None);
        runtime
            .run(&session, "init", &CancelToken::new(), &yolo())
            .unwrap();
        let run_id = runtime
            .show_session(&session)
            .unwrap()
            .runs
            .last()
            .unwrap()
            .id
            .clone();
        let turn_id = TurnId::generate();
        runtime
            .workflow_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({
                    "action":"create",
                    "name":"BG",
                    "definition":{"steps":[
                        {"type":"tool","tool":"write_file","arguments":{"path":"out.txt","contents":"hi"}},
                        {"type":"tool","tool":"read_file","arguments":{"path":"out.txt"}}
                    ]}
                }),
                &yolo(),
            )
            .unwrap();
        let id = runtime.store.list_workflows(&session).unwrap()[0]
            .id
            .clone();
        runtime
            .workflow_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"start","workflow_id":id,"background":true}),
                &yolo(),
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let run = runtime
                .store
                .latest_workflow_run(&id)
                .unwrap()
                .expect("run");
            if run.status != "running" {
                assert_eq!(run.status, "completed", "{}", run.state_json);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "workflow did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
            "hi"
        );
    }

    #[test]
    fn team_kanban_dependencies_and_review() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, dir.path().to_str().unwrap());
        Recorder::install(&runtime, vec![text_reply("ok", "stop")], None);
        runtime
            .run(&session, "init", &CancelToken::new(), &yolo())
            .unwrap();
        let run_id = runtime
            .show_session(&session)
            .unwrap()
            .runs
            .last()
            .unwrap()
            .id
            .clone();
        let turn_id = TurnId::generate();
        runtime
            .team_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"create","name":"core"}),
                &yolo(),
            )
            .unwrap();
        let team = runtime
            .store
            .list_teams(dir.path().to_str().unwrap())
            .unwrap()[0]
            .id
            .clone();
        assert_eq!(runtime.store.list_team_columns(&team).unwrap().len(), 6);
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"create","team_id":team,"title":"A"}),
            )
            .unwrap();
        let task_a = runtime.store.list_team_tasks(&team).unwrap()[0].id.clone();
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"create","team_id":team,"title":"B","depends_on":[task_a]}),
            )
            .unwrap();
        let task_b = runtime
            .store
            .list_team_tasks(&team)
            .unwrap()
            .into_iter()
            .find(|task| task.title == "B")
            .unwrap()
            .id;
        assert!(
            runtime
                .team_task_tool(
                    &session,
                    &run_id,
                    &turn_id,
                    &json!({"action":"claim","task_id":task_b}),
                )
                .is_err()
        );
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"complete","task_id":task_a}),
            )
            .unwrap();
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"claim","task_id":task_b}),
            )
            .unwrap();
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"request_review","task_id":task_b}),
            )
            .unwrap();
        let reviewed = runtime.store.get_team_task(&task_b).unwrap().unwrap();
        assert_eq!(reviewed.status, "review");
        assert_eq!(reviewed.review_state.as_deref(), Some("requested"));
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"approve","task_id":task_b}),
            )
            .unwrap();
        assert_eq!(
            runtime
                .store
                .get_team_task(&task_b)
                .unwrap()
                .unwrap()
                .status,
            "done"
        );
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"attach","task_id":task_b,"path":"README.md","mime":"text/plain","size":3}),
            )
            .unwrap();
        assert_eq!(
            runtime.store.list_team_attachments(&task_b).unwrap().len(),
            1
        );
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"link","task_id":task_b,"kind":"url","target":"https://example.com"}),
            )
            .unwrap();
        assert_eq!(runtime.store.list_team_links(&task_b).unwrap().len(), 1);
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"comment","task_id":task_b,"body":"looks good"}),
            )
            .unwrap();
        assert_eq!(runtime.store.list_team_comments(&task_b).unwrap().len(), 1);
    }

    #[test]
    fn workflow_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, dir.path().to_str().unwrap());
        Recorder::install(&runtime, vec![text_reply("ok", "stop")], None);
        runtime
            .run(&session, "init", &CancelToken::new(), &yolo())
            .unwrap();
        let run_id = runtime
            .show_session(&session)
            .unwrap()
            .runs
            .last()
            .unwrap()
            .id
            .clone();
        let turn_id = TurnId::generate();
        runtime
            .workflow_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({
                    "action":"create",
                    "name":"W",
                    "definition":{"steps":[{"tool":"read_file"},{"tool":"write_file"}]}
                }),
                &yolo(),
            )
            .unwrap();
        let id = runtime.store.list_workflows(&session).unwrap()[0]
            .id
            .clone();
        let started = runtime
            .workflow_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"start","workflow_id":id}),
                &yolo(),
            )
            .unwrap();
        assert!(started.contains("read_file"), "{started}");
        let next = runtime
            .workflow_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"advance","workflow_id":id,"result":"done"}),
                &yolo(),
            )
            .unwrap();
        assert!(next.contains("write_file"), "{next}");
        let done = runtime
            .workflow_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"advance","workflow_id":id}),
                &yolo(),
            )
            .unwrap();
        assert!(done.contains("completed"), "{done}");
    }

    #[test]
    fn execute_code_calls_blora_tools() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data.txt"), "hello").unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        Recorder::install(
            &runtime,
            vec![
                tool_reply(
                    "e",
                    "execute_code",
                    r#"{"language":"python","code":"text = call_tool('read_file', {'path': 'data.txt'})\nfinish(text)"}"#,
                ),
                text_reply("done", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "run code", &CancelToken::new(), &yolo())
            .unwrap();
        let events = runtime.events(&session).unwrap();
        let output = events
            .iter()
            .find(|event| event.event_type == "tool.output")
            .and_then(|event| event.payload.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(output.contains("result:"), "{output}");
        assert!(output.contains("hello"), "{output}");
    }

    #[test]
    fn goals_and_team_board_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, dir.path().to_str().unwrap());
        Recorder::install(&runtime, vec![text_reply("ok", "stop")], None);
        runtime
            .run(&session, "init", &CancelToken::new(), &yolo())
            .unwrap();
        let run_id = runtime
            .show_session(&session)
            .unwrap()
            .runs
            .last()
            .unwrap()
            .id
            .clone();
        let turn_id = TurnId::generate();
        runtime
            .goal_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"propose","title":"Ship"}),
            )
            .unwrap();
        let goals = runtime
            .goal_tool(&session, &run_id, &turn_id, &json!({"action":"list"}))
            .unwrap();
        assert!(goals.contains("Ship"));
        runtime
            .team_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"create","name":"core"}),
                &yolo(),
            )
            .unwrap();
        let team = runtime
            .store
            .list_teams(dir.path().to_str().unwrap())
            .unwrap()[0]
            .id
            .clone();
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"create","team_id":team,"title":"T"}),
            )
            .unwrap();
        let board = runtime
            .team_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"board","team_id":team}),
                &yolo(),
            )
            .unwrap();
        assert!(board.contains("T"));
        let task = runtime.store.list_team_tasks(&team).unwrap()[0].id.clone();
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"claim","task_id":task}),
            )
            .unwrap();
        runtime
            .team_task_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"complete","task_id":task}),
            )
            .unwrap();
        assert_eq!(
            runtime.store.get_team_task(&task).unwrap().unwrap().status,
            "done"
        );
    }

    #[test]
    fn structured_output_is_recorded_and_validated() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply(
                    "s",
                    "structured_output",
                    r#"{"schema":{"type":"object","required":["answer"],"properties":{"answer":{"type":"string"}}},"data":{"answer":"42"}}"#,
                ),
                text_reply("done", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "answer", &CancelToken::new(), &yolo())
            .unwrap();
        let projection = runtime.show_session(&session).unwrap();
        assert_eq!(
            projection.structured_output.as_ref().unwrap()["answer"],
            "42"
        );
        let events = runtime.events(&session).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "structured.output")
        );
        let requests = recorder.requests.lock().unwrap();
        assert!(
            requests[0]
                .tools
                .iter()
                .any(|tool| tool.name == "structured_output")
        );
    }

    #[test]
    fn background_subagent_runs_and_reports_status() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let mut options = yolo();
        options.mock = true;
        let id = runtime
            .spawn_subagent_background(&session, "research", "look around", &options)
            .unwrap();
        let id = AgentId::parse(id).unwrap();
        let result = runtime
            .wait_subagent(&id, std::time::Duration::from_secs(10))
            .unwrap();
        assert!(result.contains("completed"), "{result}");
        let agents = runtime.list_subagents(&session).unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].status, "completed");
        let pending = runtime.pending_subagent_summaries(&session).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(
            runtime
                .pending_subagent_summaries(&session)
                .unwrap()
                .is_empty()
        );
        runtime
            .resume_subagent(&id, "look again", &options)
            .unwrap();
        let resumed = runtime
            .wait_subagent(&id, std::time::Duration::from_secs(10))
            .unwrap();
        assert!(resumed.contains("completed"), "{resumed}");
        assert_eq!(
            runtime.pending_subagent_summaries(&session).unwrap().len(),
            1
        );
    }

    #[test]
    fn schedule_crud_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, dir.path().to_str().unwrap());
        let run_id = RunId::generate();
        let turn_id = TurnId::generate();
        let options = yolo();
        runtime
            .schedule_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"create","prompt":"do it","title":"T","delay_seconds":3600}),
                &options,
            )
            .unwrap();
        let tasks = runtime.list_tasks(Some(&session)).unwrap();
        assert_eq!(tasks.len(), 1);
        let id = tasks[0].id.clone();
        runtime
            .schedule_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"update","task_id":id,"title":"U","max_attempts":5}),
                &options,
            )
            .unwrap();
        let task = runtime.get_task(&id).unwrap();
        assert_eq!(task.title, "U");
        assert_eq!(task.max_attempts, 5);
        runtime
            .schedule_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"pause","task_id":id}),
                &options,
            )
            .unwrap();
        runtime
            .schedule_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"resume","task_id":id}),
                &options,
            )
            .unwrap();
        runtime
            .schedule_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"run_now","task_id":id}),
                &options,
            )
            .unwrap();
        runtime
            .schedule_tool(
                &session,
                &run_id,
                &turn_id,
                &json!({"action":"delete","task_id":id}),
                &options,
            )
            .unwrap();
        assert!(runtime.get_task(&id).is_err());
    }

    #[test]
    fn artifact_create_writes_file_and_event() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        Recorder::install(
            &runtime,
            vec![
                tool_reply(
                    "a",
                    "artifact",
                    r##"{"action":"create","kind":"markdown","title":"Plan","content":"# Hi"}"##,
                ),
                text_reply("done", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "make an artifact", &CancelToken::new(), &yolo())
            .unwrap();
        let events = runtime.events(&session).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "artifact.created")
        );
        let root = dir.path().join(".blora/artifacts").join(session.as_str());
        let file = std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .find(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
            .expect("markdown artifact");
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "# Hi");
    }

    #[test]
    fn plan_mode_switches_tools_and_restores_permission() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply("e", "enter_plan_mode", r#"{"reason":"design the change"}"#),
                tool_reply(
                    "w",
                    "write_file",
                    r#"{"path":"blocked.txt","contents":"x"}"#,
                ),
                tool_reply(
                    "x",
                    "exit_plan_mode",
                    r##"{"plan":"# Plan\nDo it","approve":true}"##,
                ),
                text_reply("done", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "plan it", &CancelToken::new(), &yolo())
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let plan_tools: Vec<&str> = requests[1]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert!(!plan_tools.contains(&"write_file"));
        assert!(plan_tools.contains(&"exit_plan_mode"));
        assert!(plan_tools.contains(&"read_file"));
        let restored: Vec<&str> = requests[3]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert!(restored.contains(&"write_file"));
        assert!(!dir.path().join("blocked.txt").exists());
        assert!(dir.path().join(".blora/plan.md").exists());
        let events = runtime.events(&session).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "permission.changed")
        );
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "plan.mode.changed")
        );
    }

    #[test]
    fn tool_search_enables_deferred_plugin_tools() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".blora/plugins")).unwrap();
        std::fs::write(
            dir.path().join(".blora/plugins/echo.json"),
            r#"{"name":"echo","description":"Echo a value","command":"printf '%s' {value}","parameters":{"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}}"#,
        )
        .unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let recorder = Recorder::install(
            &runtime,
            vec![
                tool_reply("t", "tool_search", r#"{"select":["plugin__echo"]}"#),
                tool_reply("p", "plugin__echo", r#"{"value":"hi"}"#),
                text_reply("done", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "hello", &CancelToken::new(), &yolo())
            .unwrap();
        let requests = recorder.requests.lock().unwrap();
        let first: Vec<&str> = requests[0].tools.iter().map(|t| t.name.as_str()).collect();
        assert!(!first.contains(&"plugin__echo"));
        assert!(first.contains(&"tool_search"));
        let second: Vec<&str> = requests[1].tools.iter().map(|t| t.name.as_str()).collect();
        assert!(second.contains(&"plugin__echo"));
        let events = runtime.events(&session).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "tool.discovered")
        );
    }

    #[test]
    fn remember_updates_memory_file_without_session_summaries() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Agent, dir.path().to_str().unwrap());
        Recorder::install(
            &runtime,
            vec![
                tool_reply("m", "remember", r#"{"key":"pkg","value":"use pnpm"}"#),
                text_reply("Done.\nRemember: deploys go through staging", "stop"),
            ],
            None,
        );
        runtime
            .run(&session, "note it", &CancelToken::new(), &yolo())
            .unwrap();
        let memory = std::fs::read_to_string(dir.path().join(".blora/memory.md")).unwrap();
        assert!(memory.contains("pkg: use pnpm"));
        assert!(memory.contains("deploys go through staging"));
        assert!(!memory.contains("session:"), "{memory}");
    }

    #[test]
    fn parses_tool_arguments() {
        assert_eq!(parse_tool_arguments("").unwrap(), json!({}));
        assert!(
            parse_tool_arguments("[1]")
                .unwrap_err()
                .contains("an array")
        );
        assert!(parse_tool_arguments("{oops").is_err());
        assert!(hit_output_limit("max_tokens") && hit_output_limit("length"));
        assert!(!hit_output_limit("stop"));
    }

    #[test]
    fn update_plan_tool_emits_plan_updated() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let run_id = RunId::generate();
        let turn_id = TurnId::generate();
        runtime
            .emit(
                &session,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::RunCreated(RunCreated {
                    mode: Mode::Code,
                    model: Some("mock".to_owned()),
                    permission_mode: Some("ask".to_owned()),
                }),
            )
            .unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        let call = ToolCall {
            id: "call_plan".to_owned(),
            name: "update_plan".to_owned(),
            arguments: json!({
                "steps": [
                    {"title": "read code", "status": "done"},
                    {"title": "write fix", "status": "in_progress"},
                    {"title": "", "status": "pending"}
                ],
                "note": "first pass"
            })
            .to_string(),
        };
        runtime
            .dispatch_tool(
                &session,
                &run_id,
                &turn_id,
                &backend,
                &call,
                &RunOptions::default(),
                &CancelToken::new(),
                Mode::Code,
                None,
                &[],
                dir.path().to_str().unwrap(),
                None,
                false,
            )
            .unwrap();
        let projection = runtime.show_session(&session).unwrap();
        assert_eq!(projection.plan.len(), 2, "blank titles are dropped");
        assert_eq!(projection.plan[1].status, "in_progress");
        assert_eq!(projection.plan_note.as_deref(), Some("first pass"));
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Tool { name, status, output, .. }
                if name == "update_plan"
                    && status == "completed"
                    && output.as_deref().is_some_and(|text| text.contains("1/2 done"))
        )));
    }

    #[test]
    fn shell_cwd_persists_across_calls() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/note.txt"), "inside\n").unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let run_id = RunId::generate();
        let turn_id = TurnId::generate();
        runtime
            .emit(
                &session,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::RunCreated(RunCreated {
                    mode: Mode::Code,
                    model: Some("mock".to_owned()),
                    permission_mode: Some("yolo".to_owned()),
                }),
            )
            .unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        let options = RunOptions::default();
        let cancel = CancelToken::new();
        runtime
            .dispatch_tool(
                &session,
                &run_id,
                &turn_id,
                &backend,
                &ToolCall {
                    id: "call_cd".to_owned(),
                    name: "shell".to_owned(),
                    arguments: json!({"command": "cd sub"}).to_string(),
                },
                &options,
                &cancel,
                Mode::Code,
                None,
                &[],
                dir.path().to_str().unwrap(),
                None,
                false,
            )
            .unwrap();
        assert_eq!(
            runtime.show_session(&session).unwrap().shell_cwd.as_deref(),
            Some("sub")
        );
        runtime
            .dispatch_tool(
                &session,
                &run_id,
                &turn_id,
                &backend,
                &ToolCall {
                    id: "call_cat".to_owned(),
                    name: "shell".to_owned(),
                    arguments: json!({"command": "cat note.txt"}).to_string(),
                },
                &options,
                &cancel,
                Mode::Code,
                None,
                &[],
                dir.path().to_str().unwrap(),
                None,
                false,
            )
            .unwrap();
        let projection = runtime.show_session(&session).unwrap();
        assert_eq!(projection.shell_cwd.as_deref(), Some("sub"));
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Tool { name, output, .. }
                if name == "shell"
                    && output.as_deref().is_some_and(|text| text.contains("inside") && text.contains("[cwd sub]"))
        )));
    }

    #[test]
    fn oversized_tool_output_is_spilled_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        // Few long lines: large enough to spill, short enough to skip read_file paging.
        let big = format!("{}\n", "x".repeat(400)).repeat(100);
        std::fs::write(dir.path().join("big.txt"), &big).unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        let run_id = RunId::generate();
        let turn_id = TurnId::generate();
        runtime
            .emit(
                &session,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::RunCreated(RunCreated {
                    mode: Mode::Code,
                    model: Some("mock".to_owned()),
                    permission_mode: None,
                }),
            )
            .unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        let call = ToolCall {
            id: "call_big".to_owned(),
            name: "read_file".to_owned(),
            arguments: json!({"path": "big.txt"}).to_string(),
        };
        runtime
            .dispatch_tool(
                &session,
                &run_id,
                &turn_id,
                &backend,
                &call,
                &RunOptions::default(),
                &CancelToken::new(),
                Mode::Code,
                None,
                &[],
                dir.path().to_str().unwrap(),
                None,
                false,
            )
            .unwrap();
        let spilled = dir.path().join(".blora/tool-output/call_big.txt");
        assert_eq!(std::fs::read_to_string(&spilled).unwrap(), big);
        let projection = runtime.show_session(&session).unwrap();
        assert!(projection.transcript.iter().any(|item| matches!(
            item,
            TranscriptItem::Tool { name, output, .. }
                if name == "read_file"
                    && output
                        .as_deref()
                        .is_some_and(|text| text.contains(".blora/tool-output/call_big.txt"))
        )));
    }

    #[test]
    fn steer_is_delivered_between_turns() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, dir.path().to_str().unwrap());
        runtime.queue_steer(&session, "also check README").unwrap();
        runtime
            .run(
                &session,
                "list files",
                &CancelToken::new(),
                &RunOptions {
                    mock: true,
                    auto_approve: true,
                    ..RunOptions::default()
                },
            )
            .unwrap();
        let projection = runtime.show_session(&session).unwrap();
        assert!(projection.transcript.iter().any(
            |item| matches!(item, TranscriptItem::User { text, .. } if text == "also check README")
        ));
        assert!(runtime.store.take_steers(&session).unwrap().is_empty());
    }

    struct FlakyProvider {
        failures: AtomicU32,
        inner: MockProvider,
    }

    impl Provider for FlakyProvider {
        fn name(&self) -> &'static str {
            "flaky"
        }

        fn complete(
            &self,
            request: &CompletionRequest,
            cancel: &CancelToken,
            on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
        ) -> Result<Completion> {
            if self.failures.fetch_sub(1, Ordering::SeqCst) > 0 {
                return Err(BloraError::provider("HTTP 503 retry-after=0: busy"));
            }
            self.inner.complete(request, cancel, on_event)
        }
    }

    #[test]
    fn retries_transient_provider_errors_then_succeeds() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, "/tmp");
        let run_id = RunId::generate();
        let turn_id = TurnId::generate();
        runtime
            .emit(
                &session,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::RunCreated(RunCreated {
                    mode: Mode::Code,
                    model: Some("mock".to_owned()),
                    permission_mode: None,
                }),
            )
            .unwrap();
        let providers: Vec<Box<dyn Provider>> = vec![Box::new(FlakyProvider {
            failures: AtomicU32::new(1),
            inner: MockProvider::new(),
        })];
        let mut index = 0;
        let request = CompletionRequest {
            model: "mock".to_owned(),
            messages: vec![blora_model::ChatMessage::text("user", "hi")],
            ..CompletionRequest::default()
        };
        let (completion, _) = runtime
            .call_with_retry(
                &session,
                &run_id,
                &turn_id,
                &providers,
                &mut index,
                "mock",
                &request,
                &CancelToken::new(),
            )
            .unwrap();
        assert!(!completion.tool_calls.is_empty());
        let events = runtime.events(&session).unwrap();
        assert!(events.iter().any(|e| e.event_type == "retry.started"));

        // Fatal errors do not retry and do not fall through past auth failures.
        let fatal: Vec<Box<dyn Provider>> = vec![
            Box::new(FlakyProvider {
                failures: AtomicU32::new(u32::MAX / 2),
                inner: MockProvider::new(),
            }),
            Box::new(MockProvider::new()),
        ];
        let mut index = 0;
        // Retries are exhausted quickly because retry-after=0.
        let (completion, _) = runtime
            .call_with_retry(
                &session,
                &run_id,
                &turn_id,
                &fatal,
                &mut index,
                "mock",
                &request,
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(index, 1);
        assert!(!completion.tool_calls.is_empty());
    }

    #[test]
    fn subscribers_receive_events_and_projection_refreshes_incrementally() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let receiver = runtime.subscribe();
        let session = session(&runtime, Mode::Code, "/tmp");
        let mut projection = blora_session::SessionProjection::new();
        assert!(
            runtime
                .refresh_projection(&session, &mut projection)
                .unwrap()
        );
        let before = projection.last_sequence;
        assert!(
            !runtime
                .refresh_projection(&session, &mut projection)
                .unwrap()
        );
        runtime
            .run_mock(
                &session,
                "hello",
                &CancelToken::new(),
                &MockRunOptions::default(),
            )
            .unwrap();
        assert!(
            runtime
                .refresh_projection(&session, &mut projection)
                .unwrap()
        );
        assert!(projection.last_sequence > before);
        assert_eq!(
            projection.last_sequence,
            runtime.last_sequence(&session).unwrap()
        );
        let seen: Vec<_> = receiver.try_iter().collect();
        assert!(seen.iter().any(|e| e.event_type == "session.created"));
        assert!(seen.iter().any(|e| e.event_type == "run.completed"));
        drop(receiver);
        // A disconnected subscriber must not break later appends.
        runtime.archive_session(&session).unwrap();
    }

    #[test]
    fn exports_and_archives_session() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, "/tmp");
        let exported = runtime.export_session(&session).unwrap();
        assert!(exported.as_array().unwrap().iter().any(|event| {
            event.get("type").and_then(|value| value.as_str()) == Some("session.created")
        }));
        runtime.archive_session(&session).unwrap();
        assert_eq!(
            runtime
                .show_session(&session)
                .unwrap()
                .session
                .unwrap()
                .status
                .as_str(),
            "archived"
        );
    }

    #[test]
    fn pause_and_resume_task() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Work, "/tmp");
        let task_id = runtime
            .create_task(CreateTask {
                session_id: session,
                title: "later".to_owned(),
                prompt: "wait".to_owned(),
                delay_until: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
                max_attempts: 1,
                auto_approve: true,
                mock: true,
                cron: None,
            })
            .unwrap();
        runtime.pause_task(&task_id).unwrap();
        assert_eq!(
            runtime.get_task(&task_id).unwrap().status.as_str(),
            "paused"
        );
        runtime.resume_task(&task_id).unwrap();
        assert_eq!(
            runtime.get_task(&task_id).unwrap().status.as_str(),
            "queued"
        );
        let listed = runtime.list_tasks(None).unwrap();
        assert_eq!(listed[0].id, task_id);
    }

    #[test]
    fn remembers_and_recalls() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        runtime
            .store
            .upsert_memory(dir.path().to_str().unwrap(), "k", "v", chrono::Utc::now())
            .unwrap();
        let row = runtime
            .store
            .get_memory(dir.path().to_str().unwrap(), "k")
            .unwrap()
            .unwrap();
        assert_eq!(row.value, "v");
    }

    #[test]
    fn searches_session_transcript() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let session = session(&runtime, Mode::Code, "/tmp");
        runtime
            .run_mock(
                &session,
                "unique-needle-xyz",
                &CancelToken::new(),
                &MockRunOptions::default(),
            )
            .unwrap();
        let hits = runtime.search_sessions("unique-needle-xyz").unwrap();
        assert_eq!(hits.len(), 1);
        assert!(runtime.search_sessions("no-such-text").unwrap().is_empty());
    }

    #[test]
    fn search_sessions_for_user_scopes_text_and_metadata() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        let (alice, _) = runtime.create_user("alice").unwrap();
        let (bob, _) = runtime.create_user("bob").unwrap();
        let a = session(&runtime, Mode::Code, "/tmp");
        let b = session(&runtime, Mode::Code, "/tmp");
        runtime.set_session_user(&a, &alice.id).unwrap();
        runtime.set_session_user(&b, &bob.id).unwrap();
        runtime
            .set_session_title(&a, "alice private title", false)
            .unwrap();
        runtime
            .set_session_title(&b, "bob private title", false)
            .unwrap();
        runtime
            .append_event(
                &a,
                None,
                KnownPayload::UserInput(UserInput {
                    text: "alice unique transcript needle".to_owned(),
                    ..Default::default()
                }),
            )
            .unwrap();
        runtime
            .append_event(
                &b,
                None,
                KnownPayload::UserInput(UserInput {
                    text: "bob unique transcript needle".to_owned(),
                    ..Default::default()
                }),
            )
            .unwrap();
        assert_eq!(
            runtime
                .search_sessions_for_user("alice unique transcript needle", Some(&alice.id))
                .unwrap()
                .len(),
            1
        );
        assert!(
            runtime
                .search_sessions_for_user("bob unique transcript needle", Some(&alice.id))
                .unwrap()
                .is_empty()
        );
        let metadata = runtime
            .search_sessions_for_user("private title", Some(&alice.id))
            .unwrap();
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0].id, a);
    }
}
