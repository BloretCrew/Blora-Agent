// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use blora_session::SessionProjection;
use blora_storage::SessionSummary;
use blora_types::{Mode, SessionId};

use crate::approval_backend::{ApprovalBackend, ApprovalSummary};
use crate::daemon_client::{
    ClientLease, DaemonClient, DaemonClientError, EventStreamMessage, canonical_event_from_frame,
};
use crate::event_pump::{RuntimeEventEffect, WakeSender, classify_runtime_event};
use crate::main_daemon_git as git;
use crate::session_lifecycle::open_mode_menu as mode_menu;
use crate::session_picker::SessionPickerBackend;

pub(crate) struct ViewUpdate {
    pub sessions: Option<Vec<SessionSummary>>,
    pub active: SessionId,
    /// Full projection for attach, resync, and state refreshes.
    pub projection: Option<SessionProjection>,
    /// Projection base sequence for a lightweight incremental update.
    pub projection_base: Option<u64>,
    pub projection_events: Vec<blora_events::EventEnvelope>,
    pub approvals: Vec<ApprovalSummary>,
    pub interrupted: bool,
    pub recovery_blocked: bool,
    pub running: bool,
    pub agent_error: Option<String>,
    /// Whether this view carries a fresh session list. `None` means the
    /// worker only produced a new projection for the same session.
    pub sessions_dirty: bool,
    /// Remembered provider/model for the active session's workspace, keyed by
    /// workspace; `None` while the daemon has not answered yet.
    pub workspace_default: Option<(String, Option<(String, String)>)>,
}

pub(crate) enum Command {
    Select(SessionId),
    /// Force a full projection refresh after an incremental update could not
    /// be applied (for example after a dropped/out-of-order event batch).
    Refresh,
    Create(Option<SessionId>, Option<Mode>),
    CreateAt {
        workspace: String,
        mode: Option<Mode>,
    },
    Submit(
        bool,
        SessionId,
        String,
        blora_policy::PermissionMode,
        bool,
        String,
        String,
        Vec<blora_content::AttachmentRef>,
    ),
    Mode(SessionId, Mode),
    Harness(SessionId, blora_types::HarnessKind),
    McpStatus(SessionId),
    Approval(SessionId, String, bool),
    Answer(SessionId, String, Option<String>),
    Exit(&'static str),
    Query(SessionId, String, String),
    CrewRoute {
        session: SessionId,
        model: String,
        workspace: Option<String>,
    },
    /// Persist an explicit provider/model choice: the active session's routing
    /// (when one is attached) and the workspace default that new sessions inherit.
    CommitRouting {
        session: Option<SessionId>,
        workspace: String,
        provider: String,
        model: String,
    },
    Review(SessionId),
    Acknowledge(SessionId, String),
    Open(SessionId, String),
    OpenMedia(SessionId, String),
    Browse(SessionId, String),
    Save(SessionId, String, String, String),
    GitPanel(SessionId, git::Request),
    GitCommit(SessionId, String, Vec<String>),
    GitSync(SessionId, &'static str),
    Usage(SessionId),
    LoadSettings,
    WebStatus(SessionId, Option<serde_json::Value>),
    GithubWorkflow(SessionId, crate::github_settings::Request),
    DaemonStatus,
    NetworkStatus(Option<serde_json::Value>),
    NetworkAction(crate::network_settings::NetworkAction),
    RestartDaemon(std::path::PathBuf),
    StopDaemon {
        stop_running: bool,
    },
    ShadowPreferences,
    UpdateRefresh,
    UpdateRun(crate::update_settings::UpdateRequest),
    SetShadowEvaluation(bool),
    LabelShadowEvaluation(String, String),
}

pub(crate) enum Reply {
    View(Box<ViewUpdate>),
    RejectedInput(SessionId, String, String),
    Status(String),
    CrewRouted(String, Result<String, String>),
    Panel(String),
    SettingsSnapshot(serde_json::Value),
    WebStatus(SessionId, Result<serde_json::Value, String>),
    GithubWorkflow(
        SessionId,
        crate::github_settings::Kind,
        Result<serde_json::Value, String>,
    ),
    Exited,
    ExitRejected(String),
    RecoveryReview(SessionId, String, String),
    Document(SessionId, String, String, String),
    Media(SessionId, String, Vec<u8>),
    Directory(
        SessionId,
        Result<crate::daemon_client::DirectoryListing, String>,
    ),
    Saved(SessionId, String, String, String),
    Usage(SessionId, blora_storage::UsageActivity),
    GitPanel(SessionId, Box<Result<git::Response, String>>),
    GitIndicator(SessionId, Option<crate::view::GitStatusInfo>),
    McpStatus(SessionId, Result<McpPayload, String>),
    DaemonStatus(Box<Result<crate::daemon_client::DaemonRuntimeStatus, String>>),
    NetworkStatus(Result<serde_json::Value, String>),
    NetworkAction(Result<serde_json::Value, String>),
    ShadowPreferences(Box<Result<crate::daemon_client::TuiPreferences, String>>),
    DaemonRestarted(Result<(), String>),
    DaemonStopped(Result<(), String>),
    UpdateStatus(Box<Result<blora_types::update::UpdateStatus, String>>),
    UpdateRunResult {
        message: Result<String, String>,
        status: Box<Result<blora_types::update::UpdateStatus, String>>,
        restart_like: bool,
    },
    AsyncJob {
        tag: &'static str,
        message: Result<String, String>,
        session: Option<SessionId>,
        payload: Option<serde_json::Value>,
    },
}

pub(crate) struct McpPayload {
    pub servers: serde_json::Value,
    pub metrics: Option<serde_json::Value>,
}

struct Attached {
    id: SessionId,
    lease: ClientLease,
    renewed: Instant,
    projection: SessionProjection,
    interrupted: bool,
    running: bool,
    pending_request: Option<String>,
    recovery: Option<(String, String)>,
    replacement: Option<(String, String)>,
    events: Receiver<EventStreamMessage>,
}

pub(crate) struct MainDaemon {
    pub client: DaemonClient,
    pub commands: CommandSender,
    pub replies: Receiver<Reply>,
    reply_tx: Sender<Reply>,
    wake: WakeSender,
}

const MAX_PENDING_COMMANDS: usize = 256;

pub(crate) struct CommandSender(Arc<WorkerInbox>);

struct WorkerInbox {
    state: Mutex<InboxState>,
    ready: Condvar,
}

#[derive(Default)]
struct InboxState {
    commands: VecDeque<Command>,
    events_ready: bool,
    closed: bool,
}

enum InboxWake {
    Command(Command),
    EventsReady,
    Timeout,
    Closed,
}

impl WorkerInbox {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(InboxState::default()),
            ready: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InboxState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn recv_timeout(&self, wait: Duration) -> InboxWake {
        let deadline = Instant::now() + wait;
        let mut state = self.lock();
        loop {
            if let Some(command) = state.commands.pop_front() {
                return InboxWake::Command(command);
            }
            if state.events_ready {
                state.events_ready = false;
                return InboxWake::EventsReady;
            }
            if state.closed {
                return InboxWake::Closed;
            }
            let now = Instant::now();
            if now >= deadline {
                return InboxWake::Timeout;
            }
            let (next, result) = self
                .ready
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(|error| error.into_inner());
            state = next;
            if result.timed_out()
                && state.commands.is_empty()
                && !state.events_ready
                && !state.closed
            {
                return InboxWake::Timeout;
            }
        }
    }

    fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_all();
    }
}

impl CommandSender {
    pub(crate) fn try_send(&self, command: Command) -> Result<(), TrySendError<Command>> {
        let mut state = self.0.lock();
        if state.closed {
            return Err(TrySendError::Disconnected(command));
        }
        if state.commands.len() >= MAX_PENDING_COMMANDS {
            return Err(TrySendError::Full(command));
        }
        state.commands.push_back(command);
        self.0.ready.notify_one();
        Ok(())
    }

    fn notify_events(&self) {
        let mut state = self.0.lock();
        if state.closed {
            return;
        }
        state.events_ready = true;
        self.0.ready.notify_one();
    }
}

impl Clone for CommandSender {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl MainDaemon {
    pub fn spawn(client: DaemonClient, wake: WakeSender) -> Self {
        let client_handle = client.clone();
        let inbox = WorkerInbox::new();
        let (reply_tx, replies) = mpsc::channel();
        let worker_tx = reply_tx.clone();
        let worker_wake = wake.clone();
        let commands = CommandSender(Arc::clone(&inbox));
        std::thread::spawn(move || {
            let mut worker = Worker {
                client,
                tx: worker_tx,
                wake: worker_wake,
                inbox: Arc::clone(&inbox),
                attached: None,
                pending_attach: None,
                last_view: None,
                workspace_default: None,
                last_error: None,
                pending_effect: None,
                full_refresh_requested: false,
                agents_dirty: false,
                last_sessions: None,
                last_event_sequence: 0,
                last_sent_sequence: 0,
            };
            let mut checked = Instant::now();
            let mut poll_due = false;
            loop {
                let event_summary = worker.events_changed();
                let had_events = event_summary.changed;
                if had_events {
                    checked = Instant::now();
                    poll_due = false;
                    if !worker.refresh_after_event(event_summary) {
                        break;
                    }
                } else if poll_due {
                    poll_due = false;
                    checked = Instant::now();
                    let mode = worker
                        .attached
                        .as_ref()
                        .map_or(RefreshMode::Projection, |active| {
                            poll_refresh_mode(
                                active.running,
                                active.pending_request.is_some(),
                                active.projection.session.is_some(),
                            )
                        });
                    if !worker.refresh_for_mode(mode) {
                        break;
                    }
                }
                let poll_every = worker
                    .attached
                    .as_ref()
                    .map_or(Duration::from_secs(3), |active| {
                        poll_interval(active.running, active.pending_request.is_some())
                    });
                let wait = poll_every.saturating_sub(checked.elapsed());
                match inbox.recv_timeout(wait) {
                    InboxWake::Command(command) => {
                        if !worker.command(command) {
                            break;
                        }
                        let summary = worker.events_changed();
                        if summary.changed {
                            if !worker.refresh_after_event(summary) {
                                break;
                            }
                            checked = Instant::now();
                        }
                    }
                    InboxWake::EventsReady => {
                        let summary = worker.events_changed();
                        if summary.changed {
                            if !worker.refresh_after_event(summary) {
                                break;
                            }
                            checked = Instant::now();
                        }
                    }
                    InboxWake::Timeout => {
                        poll_due = true;
                    }
                    InboxWake::Closed => break,
                }
            }
            inbox.close();
            if let Some(attached) = worker.attached {
                let _ = worker.client.exit_session(
                    attached.id.as_str(),
                    &attached.lease.client_id,
                    "continue",
                );
            }
        });
        Self {
            client: client_handle,
            commands,
            replies,
            reply_tx,
            wake,
        }
    }

    pub fn spawn_background<F>(&self, task: F)
    where
        F: FnOnce(&DaemonClient, Sender<Reply>) + Send + 'static,
    {
        let client = self.client.clone();
        let tx = self.reply_tx.clone();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            task(&client, tx);
            wake.notify();
        });
    }
}

struct Worker {
    client: DaemonClient,
    tx: Sender<Reply>,
    wake: WakeSender,
    inbox: Arc<WorkerInbox>,
    attached: Option<Attached>,
    /// Session to re-attach after the lease was lost (daemon restart, sleep).
    pending_attach: Option<SessionId>,
    last_view: Option<ViewFingerprint>,
    /// Workspace key and the default fetched for it. `None` value means the
    /// daemon has no default (or could not answer) for this workspace.
    workspace_default: Option<(String, Option<(String, String)>)>,
    last_error: Option<String>,
    pending_effect: Option<RuntimeEventEffect>,
    full_refresh_requested: bool,
    agents_dirty: bool,
    last_sessions: Option<Vec<SessionSummary>>,
    last_event_sequence: u64,
    last_sent_sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ViewFingerprint {
    active: SessionId,
    last_sequence: u64,
    running: bool,
    interrupted: bool,
    approvals: usize,
    agent_error: Option<String>,
    workspace_default: Option<(String, Option<(String, String)>)>,
    transcript_len: usize,
    live_assistant_len: usize,
    runs_len: usize,
    subagents_len: usize,
    subagents_state: u64,
    tasks_len: usize,
    plan_state: u64,
    projection_approvals_len: usize,
}

fn projection_presence_hash(projection: &SessionProjection) -> (u64, u64) {
    use std::hash::{Hash, Hasher};
    let mut plan = std::collections::hash_map::DefaultHasher::new();
    projection.plan.len().hash(&mut plan);
    for step in &projection.plan {
        step.title.hash(&mut plan);
        step.status.hash(&mut plan);
    }
    projection.plan_note.hash(&mut plan);
    let mut subagents = std::collections::hash_map::DefaultHasher::new();
    projection.subagents.len().hash(&mut subagents);
    for item in &projection.subagents {
        item.id.hash(&mut subagents);
        item.role.hash(&mut subagents);
        item.status.hash(&mut subagents);
        item.summary.hash(&mut subagents);
        item.progress.hash(&mut subagents);
        item.turns.hash(&mut subagents);
        item.duration_ms.hash(&mut subagents);
    }
    (plan.finish(), subagents.finish())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshMode {
    Projection,
    State,
    Full,
}

fn poll_refresh_mode(running: bool, pending_request: bool, has_session: bool) -> RefreshMode {
    // A pending submission must keep reconciling against the run ledger even
    // after `running` drops: the terminal event can arrive before the ledger
    // records the final status.
    if (running || pending_request) && has_session {
        RefreshMode::State
    } else {
        RefreshMode::Projection
    }
}

fn poll_interval(running: bool, pending_request: bool) -> Duration {
    if running || pending_request {
        Duration::from_secs(1)
    } else {
        Duration::from_secs(3)
    }
}

struct EventSummary {
    changed: bool,
    mode: RefreshMode,
    projection_base: Option<u64>,
    projection_events: Vec<blora_events::EventEnvelope>,
    running: Option<bool>,
    full_refresh: bool,
}

fn is_agent_event(kind: &str) -> bool {
    kind.starts_with("subagent.") || kind.starts_with("agent.")
}

impl Worker {
    fn send(&self, reply: Reply) -> bool {
        let Ok(()) = self.tx.send(reply) else {
            return false;
        };
        self.wake.notify();
        true
    }

    fn events_changed(&mut self) -> EventSummary {
        let Some(active) = self.attached.as_mut() else {
            return EventSummary {
                changed: false,
                mode: RefreshMode::Projection,
                projection_base: None,
                projection_events: Vec::new(),
                running: None,
                full_refresh: false,
            };
        };
        let mut changed = false;
        let mut projection_dirty = false;
        let mut state_dirty = false;
        let mut full_refresh = false;
        let mut projection_base: Option<u64> = None;
        let mut projection_events = Vec::new();
        let mut agents_dirty = std::mem::take(&mut self.agents_dirty);
        let mut running = None;
        if self.full_refresh_requested {
            self.full_refresh_requested = false;
            full_refresh = true;
        }
        if let Some(effect) = self.pending_effect.take() {
            projection_dirty |=
                effect.projection_dirty || effect.sessions_list_dirty || effect.approvals_dirty;
            state_dirty |= effect.sessions_list_dirty || effect.approvals_dirty;
        }
        for _ in 0..1024 {
            let Ok(event) = active.events.try_recv() else {
                break;
            };
            match event {
                EventStreamMessage::Event(item) => {
                    let kind = item["type"].as_str().unwrap_or("");
                    if kind == "resync_required" {
                        changed = true;
                        full_refresh = true;
                        continue;
                    }
                    if matches!(kind, "heartbeat" | "snapshot") {
                        continue;
                    }
                    let sequence = item["sequence"].as_u64().unwrap_or(0);
                    if sequence == 0 {
                        changed = true;
                        full_refresh = true;
                        continue;
                    }
                    if sequence <= active.projection.last_sequence
                        || sequence <= self.last_event_sequence
                    {
                        continue;
                    }
                    let effect = classify_runtime_event(kind);
                    changed |= effect.projection_dirty
                        || effect.sessions_list_dirty
                        || effect.approvals_dirty;
                    projection_dirty |= effect.projection_dirty;
                    state_dirty |= effect.sessions_list_dirty || effect.approvals_dirty;
                    agents_dirty |= is_agent_event(kind);
                    if effect.projection_dirty && !full_refresh {
                        let applied = match canonical_event_from_frame(&item) {
                            Some(canonical) => Self::apply_canonical_event(
                                active,
                                canonical,
                                &mut projection_base,
                                &mut projection_events,
                            ),
                            None => {
                                projection_events.clear();
                                projection_base = None;
                                full_refresh = true;
                                false
                            }
                        };
                        if !applied && !full_refresh {
                            full_refresh = true;
                        }
                    }
                    self.last_event_sequence = self.last_event_sequence.max(sequence);
                    if !full_refresh && active.projection.session.is_some() {
                        if kind == "run.started" {
                            active.running = true;
                            running = Some(true);
                        } else if matches!(
                            kind,
                            "run.completed" | "run.failed" | "run.cancelled" | "run.interrupted"
                        ) {
                            active.running = false;
                            running = Some(false);
                        }
                    }
                }
                EventStreamMessage::Canonical(canonical) => {
                    let kind = canonical.event_type.as_str();
                    if kind == "resync_required" {
                        changed = true;
                        full_refresh = true;
                        continue;
                    }
                    if matches!(kind, "heartbeat" | "snapshot") {
                        continue;
                    }
                    let sequence = canonical.sequence;
                    if sequence == 0 {
                        changed = true;
                        full_refresh = true;
                        continue;
                    }
                    if sequence <= active.projection.last_sequence
                        || sequence <= self.last_event_sequence
                    {
                        continue;
                    }
                    let effect = classify_runtime_event(kind);
                    let is_run_started = kind == "run.started";
                    let is_run_terminal = matches!(
                        kind,
                        "run.completed" | "run.failed" | "run.cancelled" | "run.interrupted"
                    );
                    changed |= effect.projection_dirty
                        || effect.sessions_list_dirty
                        || effect.approvals_dirty;
                    projection_dirty |= effect.projection_dirty;
                    state_dirty |= effect.sessions_list_dirty || effect.approvals_dirty;
                    agents_dirty |= is_agent_event(kind);
                    if effect.projection_dirty
                        && !full_refresh
                        && !Self::apply_canonical_event(
                            active,
                            canonical,
                            &mut projection_base,
                            &mut projection_events,
                        )
                    {
                        full_refresh = true;
                    }
                    self.last_event_sequence = self.last_event_sequence.max(sequence);
                    if !full_refresh && active.projection.session.is_some() {
                        if is_run_started {
                            active.running = true;
                            running = Some(true);
                        } else if is_run_terminal {
                            active.running = false;
                            running = Some(false);
                        }
                    }
                }
                EventStreamMessage::Disconnected(_) => {
                    changed = true;
                    full_refresh = true;
                }
            }
        }
        self.agents_dirty |= agents_dirty;
        let mode = if full_refresh {
            RefreshMode::Full
        } else if state_dirty {
            RefreshMode::State
        } else {
            RefreshMode::Projection
        };
        EventSummary {
            changed: changed || projection_dirty || state_dirty || full_refresh,
            mode,
            projection_base,
            projection_events,
            running,
            full_refresh,
        }
    }

    fn apply_canonical_event(
        active: &mut Attached,
        canonical: blora_events::EventEnvelope,
        projection_base: &mut Option<u64>,
        projection_events: &mut Vec<blora_events::EventEnvelope>,
    ) -> bool {
        let expected = if let Some(base) = *projection_base {
            base.saturating_add(projection_events.len() as u64 + 1)
        } else {
            active.projection.last_sequence.saturating_add(1)
        };
        let applies = canonical.session_id == active.id
            && canonical.sequence == expected
            && canonical.sequence == active.projection.last_sequence.saturating_add(1)
            && active.projection.apply(&canonical).is_ok();
        if !applies {
            active.projection = SessionProjection::new();
            projection_events.clear();
            *projection_base = None;
            return false;
        }
        if projection_base.is_none() {
            *projection_base = Some(expected.saturating_sub(1));
        }
        projection_events.push(canonical);
        true
    }

    fn refresh_after_event(&mut self, event_summary: EventSummary) -> bool {
        let mode = if event_summary.full_refresh {
            RefreshMode::Full
        } else if event_summary.changed {
            event_summary.mode
        } else {
            RefreshMode::Projection
        };
        let incremental_sequence = event_summary
            .projection_events
            .last()
            .map_or(self.last_sent_sequence, |event| event.sequence);
        if !event_summary.projection_events.is_empty() {
            let Some(active) = self.attached.as_ref() else {
                return true;
            };
            let active_id = active.id.clone();
            let interrupted = active.interrupted;
            let running = event_summary.running.unwrap_or(active.running);
            if self
                .send_view_incremental(
                    None,
                    active_id,
                    event_summary.projection_base,
                    event_summary.projection_events,
                    Vec::new(),
                    interrupted,
                    running,
                    None,
                    false,
                )
                .is_err()
            {
                return false;
            }
            self.last_sent_sequence = incremental_sequence;
            if mode == RefreshMode::Projection {
                return true;
            }
        }
        self.refresh_for_mode(mode)
    }

    fn refresh_for_mode(&mut self, requested: RefreshMode) -> bool {
        let full_refresh = requested == RefreshMode::Full
            || self
                .attached
                .as_ref()
                .is_none_or(|active| active.projection.session.is_none());
        let mode = if full_refresh {
            RefreshMode::Full
        } else if requested == RefreshMode::State {
            RefreshMode::State
        } else {
            RefreshMode::Projection
        };
        match self.update_with_mode(mode) {
            Ok(()) => {
                if self.last_error.take().is_some() {
                    // The daemon is reachable again; surface the recovery
                    // instead of leaving the last error.
                    return self.send(Reply::Status("daemon 连接已恢复".into()));
                }
                true
            }
            Err(error) => {
                if mode != RefreshMode::Full {
                    self.pending_effect = Some(RuntimeEventEffect {
                        sessions_list_dirty: true,
                        approvals_dirty: true,
                        projection_dirty: true,
                    });
                    self.full_refresh_requested = true;
                }
                // A dead daemon fails every poll; report the state once instead
                // of overwriting the status line with identical errors.
                if self.last_error.as_deref() != Some(error.as_str()) {
                    self.last_error = Some(error.clone());
                    return self.send(Reply::Status(error));
                }
                true
            }
        }
    }

    fn select(&mut self, id: SessionId) -> Result<(), String> {
        self.pending_attach = None;
        if self.attached.as_ref().is_some_and(|active| active.id == id) {
            // Re-selecting the active session still needs a reply: the UI sets
            // its switching flag when dispatching and only clears it on a
            // reply. Without a forced view the whole UI stays blocked.
            self.last_view = None;
            return self.update();
        }
        let snapshot = self.client.show_session(id.as_str()).map_err(text)?;
        if snapshot.id != id.as_str() {
            return Err("daemon returned a different session".into());
        }
        let lease = self.client.connect_session(id.as_str()).map_err(text)?;
        if let Some(active) = &self.attached {
            let release =
                self.client
                    .exit_session(active.id.as_str(), &active.lease.client_id, "continue");
            if !release
                .as_ref()
                .is_ok_and(|body| body["exit_cancelled"] == false)
            {
                let _ = self
                    .client
                    .exit_session(id.as_str(), &lease.client_id, "continue");
                return Err("daemon did not confirm release of the previous session".into());
            }
        }
        let wake_sender = CommandSender(Arc::clone(&self.inbox));
        let events = self.client.subscribe_events_with_wake(
            id.to_string(),
            snapshot.last_sequence,
            Some(Box::new(move || {
                wake_sender.notify_events();
            })),
        );
        self.attached = Some(Attached {
            id,
            lease,
            renewed: Instant::now(),
            projection: SessionProjection::new(),
            interrupted: true,
            running: false,
            pending_request: None,
            recovery: None,
            replacement: snapshot
                .interrupted_request_id
                .zip(snapshot.recovery_replacement_request_id),
            events,
        });
        self.last_event_sequence = 0;
        self.last_sent_sequence = 0;
        self.last_view = None;
        self.pending_effect = None;
        self.full_refresh_requested = false;
        self.agents_dirty = false;
        self.update()?;
        if let Some(active) = &self.attached {
            let id = active.id.clone();
            self.send(Reply::GitIndicator(
                id.clone(),
                git::indicator(&self.client, &id),
            ));
        }
        Ok(())
    }

    fn sessions_need_update(&self, next: &[SessionSummary]) -> bool {
        self.last_sessions
            .as_ref()
            .is_none_or(|old| crate::session_lifecycle::session_lists_differ(old, next))
    }

    #[allow(clippy::too_many_arguments)]
    fn send_view(
        &mut self,
        sessions: Option<Vec<SessionSummary>>,
        active: SessionId,
        projection: Option<SessionProjection>,
        approvals: Vec<ApprovalSummary>,
        interrupted: bool,
        running: bool,
        agent_error: Option<String>,
        sessions_dirty: bool,
    ) -> Result<bool, String> {
        self.send_view_with_delta(
            sessions,
            active,
            projection,
            None,
            Vec::new(),
            approvals,
            interrupted,
            running,
            agent_error,
            sessions_dirty,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn send_view_incremental(
        &mut self,
        sessions: Option<Vec<SessionSummary>>,
        active: SessionId,
        projection_base: Option<u64>,
        projection_events: Vec<blora_events::EventEnvelope>,
        approvals: Vec<ApprovalSummary>,
        interrupted: bool,
        running: bool,
        agent_error: Option<String>,
        sessions_dirty: bool,
    ) -> Result<bool, String> {
        self.send_view_with_delta(
            sessions,
            active,
            None,
            projection_base,
            projection_events,
            approvals,
            interrupted,
            running,
            agent_error,
            sessions_dirty,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn send_view_with_delta(
        &mut self,
        sessions: Option<Vec<SessionSummary>>,
        active: SessionId,
        projection: Option<SessionProjection>,
        projection_base: Option<u64>,
        projection_events: Vec<blora_events::EventEnvelope>,
        approvals: Vec<ApprovalSummary>,
        interrupted: bool,
        running: bool,
        agent_error: Option<String>,
        sessions_dirty: bool,
    ) -> Result<bool, String> {
        let update = ViewUpdate {
            sessions,
            active,
            projection,
            projection_base,
            projection_events,
            approvals,
            interrupted,
            recovery_blocked: interrupted
                && self
                    .attached
                    .as_ref()
                    .is_none_or(|active| active.replacement.is_none()),
            running,
            agent_error,
            sessions_dirty,
            workspace_default: self.workspace_default.clone(),
        };
        Ok(self.send(Reply::View(Box::new(update))))
    }

    fn update(&mut self) -> Result<(), String> {
        self.update_with_mode(RefreshMode::Full)
    }

    fn update_with_mode(&mut self, mode: RefreshMode) -> Result<(), String> {
        if self.attached.is_none() {
            if let Some(id) = self.pending_attach.take() {
                if let Err(error) = self.select(id.clone()) {
                    self.pending_attach = Some(id);
                    return Err(error);
                }
            }
            return Ok(());
        }
        let renewal_due = {
            let active = self.attached.as_ref().expect("attached");
            active.renewed.elapsed() >= Duration::from_secs((active.lease.lease_seconds / 2).max(1))
        };
        if renewal_due {
            let (id, client_id) = {
                let active = self.attached.as_ref().expect("attached");
                (active.id.clone(), active.lease.client_id.clone())
            };
            match self.client.heartbeat(id.as_str(), &client_id) {
                Ok(lease) => {
                    if let Some(active) = self.attached.as_mut() {
                        active.lease = lease;
                        active.renewed = Instant::now();
                    }
                }
                Err(error) => {
                    // Client leases live in daemon memory, so a daemon restart
                    // or a long suspend loses them. Re-attach in the
                    // background instead of making the user reselect.
                    self.attached = None;
                    self.pending_attach = Some(id);
                    return Err(format!("daemon 连接中断（{error}），正在自动重新附着"));
                }
            }
        }
        let Some(active_id) = self.attached.as_ref().map(|active| active.id.clone()) else {
            return Ok(());
        };
        if mode == RefreshMode::Projection {
            let (last_sequence, target) = {
                let active = self.attached.as_ref().expect("attached");
                (
                    active.projection.last_sequence,
                    self.last_event_sequence
                        .max(active.projection.last_sequence),
                )
            };
            if target <= last_sequence {
                return Ok(());
            }
            let events = match self.client.load_canonical_projection_events(
                &active_id,
                last_sequence,
                target,
            ) {
                Ok(events) => events,
                Err(error) => {
                    self.full_refresh_requested = true;
                    return Err(error.to_string());
                }
            };
            let active = self.attached.as_mut().expect("attached");
            for event in &events {
                if let Err(error) = active.projection.apply(event) {
                    active.projection = SessionProjection::new();
                    self.full_refresh_requested = true;
                    return Err(error.to_string());
                }
            }
            if active.projection.last_sequence != target {
                active.projection = SessionProjection::new();
                self.full_refresh_requested = true;
                return Err("canonical projection did not reach the event target".into());
            }
            let (active_id, projection_base, interrupted, running) = (
                active.id.clone(),
                last_sequence,
                active.interrupted,
                active.running,
            );
            let projection_sequence = active.projection.last_sequence;
            self.send_view_incremental(
                None,
                active_id,
                Some(projection_base),
                events,
                Vec::new(),
                interrupted,
                running,
                None,
                false,
            )?;
            self.last_sent_sequence = projection_sequence;
            return Ok(());
        }
        let (sessions, sessions_changed) =
            if mode == RefreshMode::Full || self.last_sessions.is_none() {
                let sessions = self.client.session_summaries()?;
                let changed = self.sessions_need_update(&sessions);
                self.last_sessions = Some(sessions.clone());
                (sessions, changed)
            } else if mode == RefreshMode::State {
                let fresh = self.client.session_summaries()?;
                let changed = self.sessions_need_update(&fresh);
                if changed {
                    self.last_sessions = Some(fresh.clone());
                }
                (fresh, changed)
            } else {
                (self.last_sessions.clone().unwrap_or_default(), false)
            };
        let row = sessions
            .iter()
            .find(|row| row.id == active_id)
            .ok_or("会话已不可访问")?;
        let workspace_key = row.workspace_path.clone();
        if self.workspace_default.as_ref().map(|(key, _)| key.as_str())
            != Some(workspace_key.as_str())
        {
            // Reading the workspace default is best-effort: a daemon without
            // the capability (or a transient failure) simply keeps the cached
            // selection rather than blocking the UI thread.
            let default = self
                .client
                .tui_workspace_default(&workspace_key)
                .unwrap_or(None);
            self.workspace_default = Some((workspace_key, default));
        }
        let interrupted = row.latest_run_status.as_deref() == Some("interrupted");
        self.attached.as_mut().expect("attached").interrupted = interrupted;
        let terminal_notice = self.reconcile_pending_request()?;
        let active = self.attached.as_mut().expect("attached");
        let approvals =
            if active.interrupted || row.latest_run_status.as_deref() != Some("waiting_approval") {
                Vec::new()
            } else {
                ApprovalBackend::pending_approvals(&self.client, active.id.as_str())?
            };
        let running = row.latest_run_status.as_deref().is_some_and(|status| {
            matches!(
                status,
                "queued"
                    | "running"
                    | "waiting_approval"
                    | "waiting_input"
                    | "waiting_task"
                    | "compacting"
                    | "paused"
            )
        });
        active.running = running;
        if active.projection.session.is_none()
            || row.last_sequence > active.projection.last_sequence
        {
            let target = active
                .projection
                .last_sequence
                .max(self.last_event_sequence.max(row.last_sequence));
            if let Err(error) =
                self.client
                    .advance_canonical_projection(&active.id, target, &mut active.projection)
            {
                active.projection = SessionProjection::new();
                return Err(error.to_string());
            }
        }
        let refresh_agents = (mode == RefreshMode::Full || self.agents_dirty)
            && self
                .attached
                .as_ref()
                .is_some_and(|active| !active.projection.subagents.is_empty());
        let active = self.attached.as_mut().expect("attached");
        let mut agent_notice = None;
        let mut agent_control_error = None;
        if refresh_agents {
            match crate::daemon_ui::refresh_agent_details(
                crate::daemon_ui::AgentDetailsSource::Daemon,
                self.client.list_agent_details(active.id.as_str()),
                &mut active.projection.subagents,
            ) {
                crate::daemon_ui::AgentDetailsRefresh::Forbidden(error) => {
                    agent_notice = Some(error.clone());
                    agent_control_error = Some(error);
                }
                crate::daemon_ui::AgentDetailsRefresh::Unchanged
                | crate::daemon_ui::AgentDetailsRefresh::Updated => {}
            }
        }
        self.agents_dirty = false;
        let include_sessions = sessions_changed || mode == RefreshMode::Full;
        let active_id = active.id.clone();
        let active_interrupted = active.interrupted;
        let active_running = active.running;
        let include_projection = active.projection.last_sequence > self.last_sent_sequence
            || mode == RefreshMode::Full
            || refresh_agents
            || active.projection.session.is_none();
        let (plan_state, subagents_state) = projection_presence_hash(&active.projection);
        let fingerprint = ViewFingerprint {
            active: active_id.clone(),
            last_sequence: row.last_sequence,
            running,
            interrupted: active_interrupted,
            approvals: approvals.len(),
            agent_error: agent_control_error.clone(),
            workspace_default: self.workspace_default.clone(),
            transcript_len: active.projection.transcript.len(),
            live_assistant_len: active.projection.live_assistant().map_or(0, str::len),
            runs_len: active.projection.runs.len(),
            subagents_len: active.projection.subagents.len(),
            subagents_state,
            tasks_len: active.projection.tasks.len(),
            plan_state,
            projection_approvals_len: active.projection.approvals.len(),
        };
        let force = terminal_notice.is_some()
            || agent_notice.is_some()
            || sessions_changed
            || include_projection && self.last_view.as_ref() != Some(&fingerprint);
        let projection = include_projection.then(|| active.projection.clone());
        let projection_sequence = active.projection.last_sequence;
        let projection_sent = projection.is_some();
        if self.last_view.as_ref() != Some(&fingerprint) || force {
            self.last_view = Some(fingerprint);
            if !self.send_view(
                if include_sessions {
                    Some(sessions)
                } else {
                    None
                },
                active_id,
                projection,
                approvals,
                active_interrupted,
                active_running,
                agent_control_error,
                sessions_changed,
            )? {
                return Err("terminal closed".into());
            }
            if projection_sent {
                self.last_sent_sequence = projection_sequence;
            }
        }
        if let Some(notice) = terminal_notice {
            self.send(Reply::Status(notice));
        }
        if let Some(notice) = agent_notice {
            self.send(Reply::Status(notice));
        }
        Ok(())
    }

    /// Reconcile the pending request marker with the daemon's run ledger.
    ///
    /// The terminal event can reach the TUI before the ledger records the
    /// final status, so a single check right after the event may still see
    /// `running`. Callers reconcile again on the next poll and before
    /// rejecting a new submission.
    fn reconcile_pending_request(&mut self) -> Result<Option<String>, String> {
        let Some(active) = self.attached.as_ref() else {
            return Ok(None);
        };
        let Some(request) = active.pending_request.clone() else {
            return Ok(None);
        };
        let session_id = active.id.as_str().to_owned();
        match self.client.run_status(&session_id, &request) {
            Ok(status) if status.session_id == session_id && status.request_id == request => {
                if !matches!(
                    status.status.as_str(),
                    "succeeded" | "failed" | "cancelled" | "interrupted"
                ) {
                    return Ok(None);
                }
                let notice = format!("Run {request}: {}", status.status);
                let active = self.attached.as_mut().expect("attached");
                active.interrupted |= status.status == "interrupted";
                active.pending_request = None;
                active.replacement = None;
                active.recovery = None;
                Ok(Some(notice))
            }
            Ok(_) => Err("daemon returned mismatched run status".into()),
            Err(DaemonClientError::Http { status: 404, .. }) => {
                // The run ledger has no row for this request, so the
                // submission never reached the daemon (for example the
                // connection dropped mid-restart). Nothing executed;
                // clearing the pending marker lets the user retry.
                let active = self.attached.as_mut().expect("attached");
                active.pending_request = None;
                active.replacement = None;
                Ok(Some(format!(
                    "请求 {request} 未被 daemon 记录（未提交），可重新发送"
                )))
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn active(&self, id: &SessionId) -> Result<&Attached, String> {
        self.attached
            .as_ref()
            .filter(|active| &active.id == id)
            .ok_or_else(|| "会话已切换或尚未附着".into())
    }

    fn command(&mut self, command: Command) -> bool {
        let mut draft = match &command {
            Command::Submit(_, id, prompt, ..) => Some((id.clone(), prompt.clone())),
            _ => None,
        };
        let action = (|| -> Result<(), String> {
            match command {
                Command::Exit(decision) => {
                    if let Some(active) = &self.attached {
                        match self.client.exit_session(
                            active.id.as_str(),
                            &active.lease.client_id,
                            decision,
                        ) {
                            Ok(body) if body["exit_cancelled"] == false => {}
                            other => {
                                let reason = other
                                    .err()
                                    .map_or_else(|| "daemon 未确认已退出".into(), text);
                                self.send(Reply::ExitRejected(reason));
                                return Ok(());
                            }
                        }
                    }
                    self.attached = None;
                    self.send(Reply::Exited);
                }
                Command::Select(id) => self.select(id)?,
                Command::Refresh => {
                    self.full_refresh_requested = true;
                    self.update()?;
                }
                Command::CrewRoute {
                    session: id,
                    model: model_id,
                    workspace,
                } => {
                    let result = (|| -> Result<String, String> {
                        let sequence = self.active(&id)?.projection.last_sequence;
                        let status = crate::provider_dialog::apply_crew_route(&model_id)?;
                        let routed = self.client.set_session_routing_at(
                            id.as_str(),
                            "crewrouter",
                            &model_id,
                            Some(sequence),
                        );
                        if routed.is_ok()
                            && let Some(workspace) = workspace.as_deref()
                        {
                            // Remember the explicit choice for the workspace's
                            // next new session; routing already succeeded, so a
                            // preferences failure must not fail the switch.
                            if self
                                .client
                                .update_tui_workspace_default(&workspace, "crewrouter", &model_id)
                                .is_ok()
                            {
                                self.workspace_default = Some((
                                    workspace.to_owned(),
                                    Some(("crewrouter".to_owned(), model_id.clone())),
                                ));
                            }
                        }
                        match routed {
                            Ok(_) => Ok(status),
                            Err(error) => {
                                Ok(format!("{status}，但会话路由更新失败：{}", text(error)))
                            }
                        }
                    })();
                    self.send(Reply::CrewRouted(model_id, result));
                }
                Command::CommitRouting {
                    session,
                    workspace,
                    provider,
                    model,
                } => {
                    let mut failures = Vec::new();
                    let provider = provider.trim().to_owned();
                    let model = model.trim().to_owned();
                    if provider.is_empty() || model.is_empty() {
                        self.send(Reply::Status(
                            "未能记住模型选择：供应商与模型必须都已选择".to_owned(),
                        ));
                        return Ok(());
                    }
                    if let Some(id) = session {
                        if let Err(error) =
                            self.client
                                .set_session_routing(id.as_str(), &provider, &model)
                        {
                            failures.push(format!("会话路由更新失败：{}", text(error)));
                        }
                    }
                    match self
                        .client
                        .update_tui_workspace_default(&workspace, &provider, &model)
                    {
                        Ok(_) => {
                            self.workspace_default = Some((workspace, Some((provider, model))));
                        }
                        Err(error) => {
                            failures.push(format!("工作区默认模型保存失败：{}", text(error)));
                        }
                    }
                    if !failures.is_empty() {
                        self.send(Reply::Status(failures.join("；")));
                    }
                }
                Command::Create(id, mode) => {
                    let workspace = if let Some(id) = id {
                        self.active(&id)?;
                        Some(
                            self.client
                                .show_session(id.as_str())
                                .map_err(text)?
                                .workspace_path,
                        )
                    } else {
                        None
                    };
                    let body = self
                        .client
                        .create_session_with_options(
                            None,
                            workspace.as_deref(),
                            mode.as_ref().map(|m| m.as_str()),
                        )
                        .map_err(text)?;
                    let id = SessionId::parse(body["id"].as_str().ok_or("daemon 未返回会话 ID")?)
                        .map_err(text)?;
                    self.select(id)?;
                }
                Command::CreateAt { workspace, mode } => {
                    let body = self
                        .client
                        .create_session_with_options(
                            None,
                            Some(&workspace),
                            mode.as_ref().map(|m| m.as_str()),
                        )
                        .map_err(text)?;
                    let id = SessionId::parse(body["id"].as_str().ok_or("daemon 未返回会话 ID")?)
                        .map_err(text)?;
                    self.select(id)?;
                    self.send(Reply::Status(format!("已打开项目：{workspace}")));
                }
                Command::Submit(
                    follow,
                    id,
                    prompt,
                    permission,
                    confirmed,
                    provider,
                    model,
                    attachments,
                ) => {
                    let active = self.active(&id)?;
                    if active.pending_request.is_some()
                        && !active.running
                        && let Some(notice) = self.reconcile_pending_request()?
                    {
                        self.send(Reply::Status(notice));
                    }
                    let active = self.active(&id)?;
                    let snapshot = self.client.show_session(id.as_str()).map_err(text)?;
                    if snapshot.id != id.as_str() {
                        return Err("daemon returned a different session".into());
                    }
                    let replacement = if snapshot.interrupted_request_id.is_some() {
                        let replacement = active.replacement.as_ref().filter(|(old, next)| {
                            snapshot.id == id.as_str()
                                && snapshot.interrupted_request_id.as_ref() == Some(old)
                                && snapshot.recovery_replacement_request_id.as_ref() == Some(next)
                        });
                        let Some((_, next)) = replacement else {
                            return Err("中断结果未知；请先使用 /recovery 核对历史与副作用".into());
                        };
                        Some(next.clone())
                    } else {
                        None
                    };
                    if active.pending_request.is_some() && !active.running {
                        return Err("当前提交结果尚未确认，不会发起新请求".into());
                    }
                    if active.running {
                        let mode = if follow { "follow_up" } else { "steer" };
                        let item = self
                            .client
                            .submit_input(id.as_str(), &prompt, mode, confirmed, &attachments)
                            .map_err(text)?;
                        let message = if follow {
                            format!("已排队 #{} · /queue 查看", item["id"])
                        } else {
                            crate::slash_outcome::steer_queued(active.projection.harness)
                        };
                        self.send(Reply::Status(message));
                    } else {
                        let request =
                            replacement.unwrap_or_else(|| SessionId::generate().to_string());
                        self.attached.as_mut().unwrap().pending_request = Some(request.clone());
                        match self.client.submit_main_run(
                            &id,
                            &request,
                            &prompt,
                            permission,
                            confirmed,
                            &provider,
                            &model,
                            &attachments,
                        ) {
                            Ok(receipt)
                                if receipt.session_id == id.as_str()
                                    && receipt.request_id == request
                                    && receipt.status == "accepted" =>
                            {
                                self.attached.as_mut().unwrap().replacement = None;
                                self.send(Reply::Status(format!("Run {request}: accepted")));
                            }
                            Err(
                                error @ DaemonClientError::Http {
                                    status: 400..=499, ..
                                },
                            ) => {
                                self.attached.as_mut().unwrap().pending_request = None;
                                return Err(error.to_string());
                            }
                            _ => return Err(format!("Run {request}: 提交结果未知；不会自动重试")),
                        }
                    }
                    draft = None;
                }
                Command::Mode(id, mode) => {
                    let sequence = self.active(&id)?.projection.last_sequence;
                    self.client
                        .set_session_mode_at(id.as_str(), mode.as_str(), Some(sequence))
                        .map_err(text)?;
                }
                Command::Harness(id, harness) => {
                    let sequence = self.active(&id)?.projection.last_sequence;
                    self.client
                        .set_session_harness_at(id.as_str(), harness.as_str(), Some(sequence))
                        .map_err(text)?;
                }
                Command::McpStatus(id) => {
                    let active = self.active(&id).map(|_| ());
                    let result = active.and_then(|_| {
                        self.client
                            .mcp_servers(id.as_str())
                            .map(|servers| {
                                let metrics = self.client.mcp_metrics(id.as_str()).ok();
                                McpPayload { servers, metrics }
                            })
                            .map_err(text)
                    });
                    self.send(Reply::McpStatus(id, result));
                    return Ok(());
                }
                Command::Approval(id, approval, allow) => {
                    if self.active(&id)?.interrupted {
                        return Err("中断会话不能处理历史审批".into());
                    }
                    ApprovalBackend::resolve_approval(&self.client, &approval, allow)?;
                }
                Command::Answer(id, request, answer) => {
                    if self.active(&id)?.interrupted {
                        return Err("中断会话不能处理历史问题".into());
                    }
                    crate::session_actions::SessionInputBackend::submit_answer(
                        &self.client,
                        id.as_str(),
                        &request,
                        answer.as_deref(),
                    )?;
                }
                Command::Review(id) => {
                    let active = self.active(&id)?;
                    let snapshot = self.client.show_session(id.as_str()).map_err(text)?;
                    let request = snapshot
                        .interrupted_request_id
                        .ok_or("当前没有待核对的中断请求")?;
                    if snapshot.last_sequence != active.projection.last_sequence
                        || active.projection.session.is_none()
                    {
                        return Err("尚未补齐 canonical history，请等待同步后重试".into());
                    }
                    let status = self
                        .client
                        .run_status(id.as_str(), &request)
                        .map_err(text)?;
                    if status.session_id != id.as_str()
                        || status.request_id != request
                        || status.status != "interrupted"
                    {
                        return Err("daemon 未确认当前请求仍处于中断状态".into());
                    }
                    let mut evidence = String::from(
                        "上次运行中断，结果未知。请先检查完整会话历史、已记录工具、工作区变更与相关外部系统。\n",
                    );
                    if let Some(guidance) = status.recovery_guidance {
                        for tool in guidance.recorded_tools {
                            use std::fmt::Write;
                            let _ = writeln!(
                                evidence,
                                "#{} {} {}：{}",
                                tool.sequence,
                                tool.tool.as_deref().unwrap_or("工具"),
                                tool.event,
                                tool.verification_focus
                            );
                        }
                    }
                    self.send(Reply::RecoveryReview(id, request, evidence));
                }
                Command::Acknowledge(id, request) => {
                    self.active(&id)?;
                    let active = self.attached.as_mut().unwrap();
                    if !active.interrupted {
                        return Err("会话已不处于中断状态".into());
                    }
                    let (prior, replacement) = active.recovery.get_or_insert_with(|| {
                        (request.clone(), SessionId::generate().to_string())
                    });
                    if prior != &request {
                        return Err("中断请求已变化，请重新核对".into());
                    }
                    let ack = self
                        .client
                        .acknowledge_interrupted_run(
                            id.as_str(),
                            &request,
                            &active.lease.client_id,
                            replacement,
                            true,
                            true,
                            true,
                            true,
                        )
                        .map_err(text)?;
                    if ack["acknowledged"] != true || ack["side_effects_verified"] != false {
                        return Err("daemon 未返回有效确认；不能提交新 run".into());
                    }
                    active.replacement = Some((request, replacement.clone()));
                    self.send(Reply::Status("已记录人工核对声明；副作用结果仍未知".into()));
                }
                Command::Browse(id, path) => {
                    let result = self.active(&id).and_then(|_| {
                        let rows = self
                            .client
                            .workspace_directory(id.as_str(), &path)
                            .map_err(text)?;
                        if rows.path != path {
                            return Err("daemon 返回了不同的目录".into());
                        }
                        Ok(rows)
                    });
                    self.send(Reply::Directory(id, result));
                    return Ok(());
                }
                Command::Open(id, path) => {
                    self.active(&id)?;
                    if crate::media::media_kind_for_path(std::path::Path::new(&path)).is_some() {
                        let bytes = self
                            .client
                            .workspace_media(id.as_str(), &path)
                            .map_err(text)?;
                        self.send(Reply::Media(id, path, bytes));
                    } else {
                        let body = self
                            .client
                            .editable_workspace_file(id.as_str(), &path)
                            .map_err(|error| {
                                if path == crate::view::MCP_CONFIG_PATH {
                                    format!("无法打开 {path}：{}", text(error))
                                } else {
                                    text(error)
                                }
                            })?;
                        if body["path"] != path {
                            return Err("daemon returned a different file".into());
                        }
                        let contents = body["contents"].as_str().ok_or("缺少文件内容")?.to_owned();
                        let revision = body["revision"]
                            .as_str()
                            .ok_or("缺少文件 revision")?
                            .to_owned();
                        self.send(Reply::Document(id, path, contents, revision));
                    }
                }
                Command::OpenMedia(id, path) => {
                    self.active(&id)?;
                    let bytes = self
                        .client
                        .workspace_media(id.as_str(), &path)
                        .map_err(text)?;
                    self.send(Reply::Media(id, path, bytes));
                }
                Command::Save(id, path, contents, revision) => {
                    self.active(&id)?;
                    let result = self
                        .client
                        .write_workspace_file(id.as_str(), &path, &contents, &revision)
                        .map_err(|error| format!("保存失败，草稿仍保留：{error}"))?;
                    if result["path"] != path || result["written"] != true {
                        return Err("daemon 未确认保存，草稿仍保留".into());
                    }
                    let revision = result["revision"]
                        .as_str()
                        .ok_or("缺少保存后的 revision")?
                        .to_owned();
                    self.send(Reply::Saved(id, path, contents, revision));
                }
                Command::GitPanel(id, request) => {
                    let result = self
                        .active(&id)
                        .and_then(|_| git::perform(&self.client, &id, request));
                    self.send(Reply::GitPanel(id, Box::new(result)));
                    return Ok(());
                }
                Command::GitCommit(id, message, files) => {
                    self.active(&id)?;
                    if files.is_empty() {
                        return Err("没有选择提交文件".into());
                    }
                    let result = self
                        .client
                        .git_commit(id.as_str(), &message, &files)
                        .map_err(text)?;
                    self.send(Reply::Panel(format!("{result:#}")));
                    self.send(Reply::GitIndicator(
                        id.clone(),
                        git::indicator(&self.client, &id),
                    ));
                }
                Command::GitSync(id, direction) => {
                    self.active(&id)?;
                    let result = self.client.git_sync(id.as_str(), direction).map_err(text)?;
                    self.send(Reply::Panel(format!("{result:#}")));
                    self.send(Reply::GitIndicator(
                        id.clone(),
                        git::indicator(&self.client, &id),
                    ));
                }
                Command::Usage(id) => {
                    self.active(&id)?;
                    let activity = crate::usage_backend::UsageActivityBackend::usage_activity(
                        &self.client,
                        100_000,
                    )?;
                    self.send(Reply::Usage(id, activity));
                }
                Command::WebStatus(id, update) => {
                    let result = self.active(&id).and_then(|_| {
                        match update {
                            Some(body) => self.client.set_web_access(id.as_str(), &body),
                            None => self.client.web_access_status(id.as_str()),
                        }
                        .map_err(crate::web_access::daemon_error)
                    });
                    self.send(Reply::WebStatus(id, result));
                }
                Command::GithubWorkflow(id, request) => {
                    let kind = request.kind();
                    let result = match request {
                        crate::github_settings::Request::Load => {
                            self.client.github_workflow(id.as_str())
                        }
                        crate::github_settings::Request::Preview(body) => {
                            self.client.preview_github_workflow(id.as_str(), &body)
                        }
                        crate::github_settings::Request::Install(body) => {
                            self.client.install_github_workflow(id.as_str(), &body)
                        }
                    }
                    .map_err(text);
                    self.send(Reply::GithubWorkflow(id, kind, result));
                }
                Command::LoadSettings => {
                    let settings = self.client.settings().map_err(text)?;
                    self.send(Reply::SettingsSnapshot(settings));
                }
                Command::DaemonStatus => {
                    let status = self.client.runtime_status().map_err(text);
                    self.send(Reply::DaemonStatus(Box::new(status)));
                }
                Command::NetworkStatus(update) => {
                    let result = match update {
                        Some(body) => self.client.update_network_settings(&body),
                        None => self.client.network_settings(),
                    }
                    .map_err(|error| match error {
                        DaemonClientError::Http {
                            status: 404 | 405, ..
                        } => "此 daemon 不支持网络设置，请升级并重启 daemon".to_owned(),
                        DaemonClientError::Http { status: 409, .. } => {
                            "网络设置已改变，请重新读取后再修改".to_owned()
                        }
                        DaemonClientError::Http { status: 403, .. } => {
                            "仅本机可管理 daemon 网络设置".to_owned()
                        }
                        other => text(other),
                    });
                    self.send(Reply::NetworkStatus(result));
                }
                Command::NetworkAction(action) => {
                    let request = match action {
                        crate::network_settings::NetworkAction::Pairing => {
                            self.client.create_network_pairing()
                        }
                        crate::network_settings::NetworkAction::RevokeSessions => {
                            self.client.revoke_network_sessions()
                        }
                        crate::network_settings::NetworkAction::ClearFailures => {
                            self.client.clear_network_failures()
                        }
                    };
                    let result = request.map_err(|error| match error {
                        DaemonClientError::Http {
                            status: 404 | 405, ..
                        } => "此 daemon 不支持该网络操作，请升级并重启 daemon".to_owned(),
                        DaemonClientError::Http { status: 403, .. } => {
                            "仅本机可执行该网络操作".to_owned()
                        }
                        other => text(other),
                    });
                    self.send(Reply::NetworkAction(result));
                }
                Command::ShadowPreferences => {
                    let preferences = self.client.tui_preferences().map_err(text);
                    self.send(Reply::ShadowPreferences(Box::new(preferences)));
                }
                Command::UpdateRefresh => {
                    let status = crate::update_settings::refresh_status(&self.client);
                    self.send(Reply::UpdateStatus(Box::new(status)));
                }
                Command::UpdateRun(request) => {
                    let is_config = matches!(
                        request,
                        crate::update_settings::UpdateRequest::Config { .. }
                    );
                    let restart_like = matches!(
                        request,
                        crate::update_settings::UpdateRequest::Apply { .. }
                            | crate::update_settings::UpdateRequest::Rollback
                    );
                    let message = crate::update_settings::run_request(&self.client, request);
                    if restart_like {
                        // Helper restarts the daemon on a new port; refresh discovery like RestartDaemon.
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(60);
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        while std::time::Instant::now() < deadline {
                            if self.client.refresh_connection().is_ok()
                                && crate::update_settings::refresh_status(&self.client).is_ok()
                            {
                                self.attached = None;
                                self.last_view = None;
                                let _ = self.update();
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(500));
                        }
                    }
                    let status = crate::update_settings::refresh_status(&self.client);
                    if is_config || message.is_ok() || !restart_like {
                        self.send(Reply::UpdateRunResult {
                            message,
                            status: Box::new(status),
                            restart_like,
                        });
                    } else {
                        self.send(Reply::UpdateRunResult {
                            message,
                            status: Box::new(status),
                            restart_like,
                        });
                    }
                }
                Command::SetShadowEvaluation(enabled) => {
                    let result = self
                        .client
                        .set_permission_shadow_evaluation(enabled)
                        .map(|_| ())
                        .map_err(text);
                    self.send(Reply::Panel(match result {
                        Ok(()) => format!("影子评估已{}", if enabled { "开启" } else { "关闭" }),
                        Err(error) => format!("保存设置失败：{error}"),
                    }));
                    let preferences = self.client.tui_preferences().map_err(text);
                    self.send(Reply::ShadowPreferences(Box::new(preferences)));
                }
                Command::LabelShadowEvaluation(candidate, verdict) => {
                    let result = self
                        .client
                        .label_permission_shadow_evaluation(&candidate, &verdict)
                        .map_err(text);
                    self.send(Reply::Panel(result.map_or_else(
                        |error| format!("标注失败：{error}"),
                        |_| "已保存人工标注".to_owned(),
                    )));
                    let preferences = self.client.tui_preferences().map_err(text);
                    self.send(Reply::ShadowPreferences(Box::new(preferences)));
                }
                Command::StopDaemon { stop_running } => {
                    match self.client.stop_daemon(stop_running) {
                        Ok(_) => {
                            self.attached = None;
                            self.send(Reply::DaemonStopped(Ok(())));
                        }
                        Err(error) => {
                            self.send(Reply::DaemonStopped(Err(text(error))));
                        }
                    }
                }
                Command::RestartDaemon(workspace) => {
                    let active = self.attached.as_ref().map(|active| active.id.clone());
                    match restart_daemon(&self.client, &workspace) {
                        Ok(()) => {
                            // The replacement daemon publishes a new discovery
                            // record (usually on a new ephemeral port). Follow
                            // it and re-attach instead of exiting the UI.
                            let _ = self.client.refresh_connection();
                            self.attached = None;
                            self.last_view = None;
                            self.pending_attach = active;
                            let _ = self.update();
                            self.send(Reply::DaemonRestarted(Ok(())));
                        }
                        Err(error) => {
                            self.send(Reply::DaemonRestarted(Err(error)));
                        }
                    }
                }
                Command::Query(id, query, args) => {
                    self.active(&id)?;
                    let result = match query.as_str() {
                        "queue" => self.client.inbox_command(id.as_str(), &args)?,
                        "agent-inbox" => self
                            .client
                            .agent_inbox_command(id.as_str(), &args)
                            .map_err(text)?,
                        "team-board" => self
                            .client
                            .team_board_command(id.as_str(), &args)
                            .map_err(text)?,
                        "steer" | "interject" => {
                            self.client
                                .submit_input(id.as_str(), &args, "steer", false, &[])
                                .map_err(text)?;
                            "已提交引导消息".into()
                        }
                        "usage" => {
                            let usage = self.client.usage(Some(id.as_str())).map_err(text)?;
                            format!(
                                "用量统计\n输入 Token：{}\n输出 Token：{}\n缓存命中：{}",
                                usage.input_tokens, usage.output_tokens, usage.cached_tokens
                            )
                        }
                        "tasks" => {
                            let tasks = self.client.list_tasks(Some(id.as_str())).map_err(text)?;
                            if tasks.is_empty() {
                                "暂无后台任务".into()
                            } else {
                                tasks
                                    .into_iter()
                                    .map(|task| {
                                        let cron = task
                                            .cron
                                            .as_deref()
                                            .map(|c| format!(" · cron: {c}"))
                                            .unwrap_or_default();
                                        format!(
                                            "[{}] {}  {}{}",
                                            task.status, task.id, task.title, cron
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            }
                        }
                        "plugins" => {
                            let value = self.client.plugins().map_err(text)?;
                            let items = value
                                .get("plugins")
                                .and_then(serde_json::Value::as_array)
                                .or_else(|| value.as_array());
                            match items {
                                Some(rows) if rows.is_empty() => "暂无已安装插件".into(),
                                Some(rows) => rows
                                    .iter()
                                    .map(|row| {
                                        let name = row["name"].as_str().unwrap_or("unnamed");
                                        let desc = row["description"].as_str().unwrap_or("");
                                        if desc.is_empty() {
                                            name.to_owned()
                                        } else {
                                            format!("{name} — {desc}")
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                                None => format!("{value:#}"),
                            }
                        }
                        "memory" | "recall" => {
                            let result = self.client.session_memories(&id).map_err(text)?;
                            let rows = result["memories"].as_array().ok_or("缺少记忆列表")?;
                            let filter = args.to_lowercase();
                            let lines = rows
                                .iter()
                                .filter_map(|row| {
                                    let (key, value) =
                                        (row["key"].as_str()?, row["value"].as_str()?);
                                    (filter.is_empty()
                                        || key.to_lowercase().contains(&filter)
                                        || value.to_lowercase().contains(&filter))
                                    .then(|| format!("{key}: {value}"))
                                })
                                .take(100)
                                .collect::<Vec<_>>();
                            if lines.is_empty() {
                                "没有匹配的记忆".into()
                            } else {
                                lines.join("\n")
                            }
                        }
                        "remember" => {
                            let (key, value) = args
                                .split_once(char::is_whitespace)
                                .ok_or("用法：/remember <键> <内容>")?;
                            self.client
                                .update_session_memory(&id, "remember", key, value.trim())
                                .map_err(text)?;
                            "已保存会话工作区记忆".into()
                        }
                        "forget" if !args.is_empty() => {
                            let result = self
                                .client
                                .update_session_memory(&id, "forget", &args, "")
                                .map_err(text)?;
                            if result["forgotten"] == true {
                                "已删除记忆".into()
                            } else {
                                "未找到该记忆".into()
                            }
                        }
                        "permissions" | "web-access" => {
                            let permissions = query == "permissions";
                            let web = self
                                .client
                                .web_access_status(id.as_str())
                                .map_err(crate::web_access::daemon_error)
                                .and_then(|status| {
                                    crate::web_access::run(
                                        "daemon",
                                        if permissions { "" } else { &args },
                                        status,
                                        |body| {
                                            self.client
                                                .set_web_access(id.as_str(), body)
                                                .map_err(crate::web_access::daemon_error)
                                        },
                                    )
                                })
                                .unwrap_or_else(|error| error);
                            if permissions {
                                format!("{args}\n{web}")
                            } else {
                                web
                            }
                        }
                        "settings" => format!("{}", self.client.settings().map_err(text)?),
                        "open" if !args.is_empty() => {
                            let file = self
                                .client
                                .workspace_file(id.as_str(), &args)
                                .map_err(text)?;
                            file["contents"]
                                .as_str()
                                .ok_or("daemon 未返回文件内容")?
                                .to_owned()
                        }
                        "resume" => {
                            self.client.resume_session(id.as_str()).map_err(text)?;
                            "会话已恢复".into()
                        }
                        "cancel" | "stop" => {
                            self.client.cancel_session(id.as_str()).map_err(text)?;
                            "已请求取消当前运行".into()
                        }
                        "archive" => {
                            self.client.archive_session(id.as_str()).map_err(text)?;
                            "会话已归档".into()
                        }
                        "fork" => {
                            let result = self.client.fork_session(id.as_str()).map_err(text)?;
                            let id = SessionId::parse(
                                result["id"].as_str().ok_or("daemon 未返回派生会话 ID")?,
                            )
                            .map_err(text)?;
                            self.select(id)?;
                            return Ok(());
                        }
                        "git" => {
                            let (action, file) = args.split_once(' ').unwrap_or((&args, ""));
                            let action = if action.is_empty() { "status" } else { action };
                            if !matches!(action, "status" | "files" | "diff" | "log") {
                                return Err("用法：/git [status|files|diff [文件]|log]".into());
                            }
                            let value = self
                                .client
                                .git_read(
                                    id.as_str(),
                                    action,
                                    (!file.is_empty()).then_some(file.trim()),
                                )
                                .map_err(text)?;
                            value[action]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("{value:#}"))
                        }
                        "route" => {
                            let (provider, model) = args
                                .split_once(' ')
                                .ok_or("用法：/route <provider> <model>")?;
                            let sequence = self.active(&id)?.projection.last_sequence;
                            self.client
                                .set_session_routing_at(
                                    id.as_str(),
                                    provider,
                                    model.trim(),
                                    Some(sequence),
                                )
                                .map_err(text)?;
                            "已更新会话模型路由".into()
                        }
                        "task-pause" | "task-resume" | "task-cancel" => {
                            let tasks = self.client.list_tasks(Some(id.as_str())).map_err(text)?;
                            if !tasks.iter().any(|task| task.id == args) {
                                return Err("任务不属于当前会话".into());
                            }
                            let result = match query.as_str() {
                                "task-pause" => self.client.pause_task(&args),
                                "task-resume" => self.client.resume_task(&args),
                                _ => self.client.cancel_task(&args),
                            }
                            .map_err(text)?;
                            format!("{result}")
                        }
                        "timeline" => {
                            let page =
                                self.client.canonical_event_page(&id, 0, 30).map_err(text)?;
                            if page.events.is_empty() {
                                "暂无会话事件".into()
                            } else {
                                page.events
                                    .iter()
                                    .map(|item| {
                                        format!("#{:<4} {}", item.sequence, item.event_type)
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            }
                        }
                        "doctor" => {
                            let daemon_status = self.client.daemon_status().map_err(text)?;
                            let settings = self.client.settings().map_err(text)?;
                            let status_str = daemon_status["status"].as_str().unwrap_or("ready");
                            let provider_raw = settings["provider"].as_str().unwrap_or("-");
                            let provider = crate::view::pretty_route_id(provider_raw);
                            let model_raw = settings["model"].as_str().unwrap_or("-");
                            let model = if model_raw == "-" {
                                model_raw.to_owned()
                            } else {
                                crate::view::display_model_name(model_raw, provider_raw)
                            };
                            let exec = settings["exec"].as_str().unwrap_or("local");
                            let web = self.client.web_access_status(id.as_str()).ok();
                            let network = web
                                .as_ref()
                                .and_then(|value| value["network"].as_str())
                                .unwrap_or("未知");
                            let pty = settings["pty"].as_bool().unwrap_or(false);
                            let worktree = settings["worktree"].as_bool().unwrap_or(false);
                            format!(
                                "daemon：{status_str}\n供应商：{provider}\n模型：{model}\n主题：{} {}\n执行：{exec} · network={network} · pty={pty} · worktree={worktree}",
                                crate::theme::palette().as_str(),
                                crate::theme::scheme().as_str(),
                            )
                        }
                        _ => return Err(format!("未知命令 /{query}（输入 /help 查看）")),
                    };
                    self.send(Reply::Panel(result));
                }
            }
            self.update()
        })();
        if let Err(error) = action {
            if let Some((id, prompt)) = draft {
                return self.send(Reply::RejectedInput(id, prompt, error));
            }
            return self.send(Reply::Status(error));
        }
        true
    }
}

pub(super) struct ToolDialogTargets<'a> {
    pub stack: &'a mut crate::dialogs::DialogStack,
    pub dialog: &'a mut Option<crate::view::ToolDialog>,
    pub detail: &'a mut Option<crate::view::ToolDetailDialog>,
}

/// Route tool-summary clicks and tool-dialog keys/clicks in the daemon-backed
/// main TUI. Returns true when the event was handled here.
pub(super) fn route_tool_event(
    event: &crossterm::event::Event,
    hits: &crate::view::HitMap,
    projection: Option<&SessionProjection>,
    side_chat: Option<(&SessionId, &SessionProjection)>,
    targets: ToolDialogTargets<'_>,
) -> bool {
    use crossterm::event::{KeyEventKind, MouseButton, MouseEventKind};

    let top = targets.stack.top();
    let tool_modal = matches!(
        top,
        Some(crate::dialogs::DialogId::Tool | crate::dialogs::DialogId::ToolDetail)
    );
    if !tool_modal {
        if top.is_some() {
            return false;
        }
        let crossterm::event::Event::Mouse(mouse) = event else {
            return false;
        };
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }
        let hit = hits.hit(mouse.column, mouse.row);
        return crate::input_routing::dispatch_tool_summary_pointer(
            top,
            hit.as_ref(),
            true,
            projection,
            side_chat,
            targets.stack,
            targets.dialog,
            targets.detail,
        );
    }

    let top = top.expect("tool modal has a top id");
    match event {
        crossterm::event::Event::Key(key) if key.kind == KeyEventKind::Press => {
            if key.code != crossterm::event::KeyCode::Esc {
                let minimized = match top {
                    crate::dialogs::DialogId::Tool => targets
                        .dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.minimized),
                    crate::dialogs::DialogId::ToolDetail => targets
                        .detail
                        .as_ref()
                        .is_some_and(|dialog| dialog.minimized),
                    _ => false,
                };
                if minimized {
                    if key.code == crossterm::event::KeyCode::Enter {
                        match top {
                            crate::dialogs::DialogId::Tool => {
                                if let Some(dialog) = targets.dialog.as_mut() {
                                    dialog.minimized = false;
                                }
                            }
                            crate::dialogs::DialogId::ToolDetail => {
                                if let Some(dialog) = targets.detail.as_mut() {
                                    dialog.minimized = false;
                                }
                            }
                            _ => {}
                        }
                    }
                    return true;
                }
            }
            crate::input_routing::tool_key(
                top,
                targets.dialog,
                targets.detail,
                targets.stack,
                key.code,
            );
            true
        }
        crossterm::event::Event::Mouse(mouse) => {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                let hit = hits.hit(mouse.column, mouse.row);
                match hit {
                    Some(crate::view::Hit::TrafficClose) => {
                        match top {
                            crate::dialogs::DialogId::Tool => *targets.dialog = None,
                            crate::dialogs::DialogId::ToolDetail => *targets.detail = None,
                            _ => {}
                        }
                        return true;
                    }
                    Some(crate::view::Hit::TrafficMinimize) => {
                        apply_tool_window_action(
                            top,
                            crate::traffic_controls::WindowAction::Minimize,
                            targets.dialog,
                            targets.detail,
                        );
                        return true;
                    }
                    Some(crate::view::Hit::TrafficOpenBrowser) => {
                        apply_tool_window_action(
                            top,
                            crate::traffic_controls::WindowAction::ToggleFullscreen,
                            targets.dialog,
                            targets.detail,
                        );
                        return true;
                    }
                    _ => {}
                }
                if top == crate::dialogs::DialogId::Tool {
                    crate::input_routing::dispatch_tool_detail_pointer(
                        Some(top),
                        hit.as_ref(),
                        &*targets.dialog,
                        targets.stack,
                        targets.detail,
                    );
                }
            } else if matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) {
                let down = mouse.kind == MouseEventKind::ScrollDown;
                if top == crate::dialogs::DialogId::ToolDetail {
                    if let Some(detail) = targets.detail.as_mut() {
                        for _ in 0..3 {
                            detail.scroll_by(down);
                        }
                    }
                } else {
                    let code = if down {
                        crossterm::event::KeyCode::Down
                    } else {
                        crossterm::event::KeyCode::Up
                    };
                    crate::input_routing::tool_key(
                        top,
                        targets.dialog,
                        targets.detail,
                        targets.stack,
                        code,
                    );
                }
            }
            true
        }
        _ => false,
    }
}

fn apply_tool_window_action(
    top: crate::dialogs::DialogId,
    action: crate::traffic_controls::WindowAction,
    dialog: &mut Option<crate::view::ToolDialog>,
    detail: &mut Option<crate::view::ToolDetailDialog>,
) {
    match top {
        crate::dialogs::DialogId::Tool => {
            if let Some(dialog) = dialog.as_mut() {
                crate::traffic_controls::apply_window_action(
                    action,
                    &mut dialog.minimized,
                    &mut dialog.fullscreen,
                );
            }
        }
        crate::dialogs::DialogId::ToolDetail => {
            if let Some(detail) = detail.as_mut() {
                crate::traffic_controls::apply_window_action(
                    action,
                    &mut detail.minimized,
                    &mut detail.fullscreen,
                );
            }
        }
        _ => {}
    }
}

/// Follow-ups requested by the connection center (open the model wizard,
/// model library, or start an OAuth login). The Connect dialog stays below so
/// the user can return to the remote half.
fn apply_connect_outcome(dialogs: &mut DaemonDialogTargets<'_, '_, '_>) {
    let Some(outcome) = dialogs
        .connect_dialog
        .as_mut()
        .and_then(|dialog| dialog.outcome.take())
    else {
        return;
    };
    match outcome {
        crate::view::ConnectOutcome::OpenModelSetup { browse } => {
            dialogs
                .dialog_stack
                .activate(crate::dialogs::DialogId::Connect);
            if browse {
                dialogs
                    .dialog_stack
                    .activate(crate::dialogs::DialogId::Provider);
                let model = dialogs.model.clone();
                *dialogs.provider_dialog = Some(crate::provider_dialog::open_provider_dialog(
                    "crewrouter",
                    &model,
                    dialogs.logged_in,
                ));
                if let Some(dialog) = dialogs.provider_dialog.as_mut() {
                    dialogs.provider_jobs.ensure_library(dialog, dialogs.scope);
                }
            } else {
                let server = dialogs
                    .connect_dialog
                    .as_ref()
                    .map(|dialog| dialog.server_input.clone())
                    .unwrap_or_default();
                dialogs
                    .dialog_stack
                    .activate(crate::dialogs::DialogId::AddProvider);
                *dialogs.add_dialog =
                    Some(crate::add_provider::open_crewrouter_api_key_dialog(&server));
            }
        }
        crate::view::ConnectOutcome::Login { server } => {
            dialogs
                .dialog_stack
                .activate(crate::dialogs::DialogId::Connect);
            dialogs
                .dialog_stack
                .activate(crate::dialogs::DialogId::AddProvider);
            let mut dialog = crate::add_provider::open_crewrouter_login_dialog(&server);
            dialogs
                .provider_jobs
                .start_oauth(&mut dialog, dialogs.scope);
            *dialogs.add_dialog = Some(dialog);
        }
    }
}

/// CrewRouter model connection was stored: close the wizard, refresh the
/// connection center's model half, and show the summary. Session routing is
/// intentionally left unchanged.
fn finish_model_connect(
    dialogs: &mut DaemonDialogTargets<'_, '_, '_>,
    message: String,
    status: &mut String,
) {
    crate::connect_wizard::refresh_model_half(dialogs.connect_dialog);
    if let Some(connect) = dialogs.connect_dialog.as_mut() {
        connect.notice = Some(message.clone());
    }
    *status = message;
}

#[derive(Default)]
pub(crate) struct DrainResult {
    pub exit: bool,
    pub changed: bool,
    pub sessions_changed: bool,
    pub projection_resync_required: bool,
}

/// Open the provider/model picker dialog above the settings page when a settings row (the
/// new-conversation default model or a model-page purpose row) asked for it.
fn open_new_session_model_picker<'scope>(
    settings_dialog: Option<&crate::view::SettingsDialog>,
    provider_dialog: &mut Option<crate::view::ProviderDialog>,
    dialog_stack: &mut crate::dialogs::DialogStack,
    provider_jobs: &mut crate::provider_jobs::ProviderJobs,
    scope: &'scope std::thread::Scope<'scope, '_>,
    logged_in: bool,
) {
    let Some(settings) = settings_dialog else {
        return;
    };
    let Some(_target) = settings.picking_model_target() else {
        return;
    };
    if provider_dialog.is_some() {
        return;
    }
    let (provider, model) = crate::settings::settings_model_pick_initial(settings);
    dialog_stack.activate(crate::dialogs::DialogId::Provider);
    *provider_dialog = Some(crate::provider_dialog::open_provider_dialog(
        &provider, &model, logged_in,
    ));
    if let Some(dialog) = provider_dialog.as_mut() {
        provider_jobs.ensure_library(dialog, scope);
    }
}

pub(crate) struct DaemonDialogTargets<'a, 'scope, 'env> {
    pub top_dialog: Option<crate::dialogs::DialogId>,
    pub dialog_stack: &'a mut crate::dialogs::DialogStack,
    pub mcp_dialog: &'a mut Option<crate::view::McpDialog>,
    pub settings_dialog: &'a mut Option<crate::view::SettingsDialog>,
    pub provider_dialog: &'a mut Option<crate::view::ProviderDialog>,
    pub add_dialog: &'a mut Option<crate::view::AddProviderDialog>,
    pub provider_jobs: &'a mut crate::provider_jobs::ProviderJobs,
    pub scope: &'scope std::thread::Scope<'scope, 'env>,
    pub theme_dialog: &'a mut Option<crate::view::ThemeDialog>,
    pub connect_dialog: &'a mut Option<crate::view::ConnectDialog>,
    pub permission_dialog: &'a mut Option<crate::view::PermissionDialog>,
    pub confirmed_permission: &'a mut blora_policy::PermissionMode,
    pub harness_dialog: &'a mut Option<crate::view::HarnessDialog>,
    pub project_picker: &'a mut Option<crate::view::ProjectPicker>,
    pub folder_picker: &'a mut Option<crate::view::FolderPicker>,
    pub tool_dialog: &'a mut Option<crate::view::ToolDialog>,
    pub tool_detail_dialog: &'a mut Option<crate::view::ToolDetailDialog>,
    pub onboarding: &'a mut Option<crate::onboarding::Onboarding>,
    pub image_zoom: &'a mut Option<crate::view::ImageZoomDialog>,
    pub logged_in: bool,
    pub display_preferences: &'a dyn crate::display_preferences::DisplayPreferencesBackend,
    pub reduce_motion: &'a mut bool,
    pub message_roles: &'a mut bool,
    pub hide_tools: &'a mut bool,
    pub model: &'a mut String,
    pub provider: &'a mut String,
    pub search: &'a mut Option<String>,
}

fn close_image_zoom_event(
    event: &crossterm::event::Event,
    image_zoom: &mut Option<crate::view::ImageZoomDialog>,
) -> bool {
    let close = matches!(
        event,
        crossterm::event::Event::Mouse(mouse)
            if mouse.kind == crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
    ) || matches!(
        event,
        crossterm::event::Event::Key(key)
            if key.kind == crossterm::event::KeyEventKind::Press
                && key.code == crossterm::event::KeyCode::Esc
    );
    if close {
        *image_zoom = None;
    }
    true
}

pub(crate) fn toggle_image_zoom_fullscreen(zoom: &mut Option<crate::view::ImageZoomDialog>) {
    if let Some(dialog) = zoom.as_mut() {
        dialog.fullscreen = !dialog.fullscreen;
    }
}

#[derive(Default)]
pub(crate) struct Ui {
    draft_attachments: crate::clipboard::DraftAttachments,
    active: Option<SessionId>,
    pub approvals: Vec<ApprovalSummary>,
    pub interrupted: bool,
    recovery_blocked: bool,
    pub running: bool,
    exiting: bool,
    confirm_exit: bool,
    confirm_exit_selected: usize,
    switching: bool,
    recovery_review: Option<(SessionId, String)>,
    revisions: std::collections::HashMap<String, String>,
    confirmation: Option<Command>,
    git: git::Ui,
    browsing: bool,
    settings_loaded: bool,
    workspace_default: Option<(String, Option<(String, String)>)>,
    /// One-shot startup warning held until the daemon attaches its first
    /// active session, whose initial view normally clears the status line.
    pending_permission_warning: Option<String>,
    pending_passport_error: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn apply_daemon_permission_change(
    daemon: Option<&MainDaemon>,
    active_session: Option<&SessionId>,
    main_owner: bool,
    previous_main: blora_policy::PermissionMode,
    previous_side: Option<blora_policy::PermissionMode>,
    selected: blora_policy::PermissionMode,
    permission: &mut blora_policy::PermissionMode,
    right: &mut crate::right_panel::RightPanel,
    confirmed: &mut blora_policy::PermissionMode,
    preferences: &dyn crate::display_preferences::DisplayPreferencesBackend,
    status: &mut String,
) -> bool {
    if main_owner {
        let previous = *permission;
        if let Some(active_session) = active_session {
            let Some(daemon) = daemon else {
                *status = "权限切换失败：daemon 客户端不可用".to_owned();
                return false;
            };
            let target = active_session.clone();
            daemon.spawn_background(move |client, tx| {
                let result = client
                    .set_session_permission(
                        target.as_str(),
                        selected,
                        selected == blora_policy::PermissionMode::Yolo,
                    )
                    .map(|_| "权限已更新".to_owned())
                    .map_err(|error| error.to_string());
                let message = result.map_err(|error| format!("权限切换失败：{error}"));
                let _ = tx.send(Reply::AsyncJob {
                    tag: if message.is_ok() {
                        "permission_ok"
                    } else {
                        "permission_err"
                    },
                    message,
                    session: Some(target),
                    payload: Some(serde_json::json!({ "mode": selected.as_str() })),
                });
            });
        }
        *permission = selected;
        *status =
            crate::traffic_controls::commit_main_mode(previous, selected, confirmed, preferences);
        true
    } else {
        let previous = previous_side.unwrap_or(previous_main);
        let needs_confirmation = selected == blora_policy::PermissionMode::Yolo
            && !right
                .control_chat()
                .is_some_and(|chat| chat.is_permission_confirmed(selected));
        if selected == previous && !needs_confirmation {
            *status = crate::i18n::permission_changed(selected);
            return false;
        }
        let Some(chat_id) = right.control_chat().map(|chat| chat.id.clone()) else {
            *status = "侧聊会话不可用，权限切换失败".to_owned();
            return false;
        };
        let Some(daemon) = daemon else {
            *status = "侧聊权限切换失败：daemon 客户端不可用".to_owned();
            return false;
        };
        daemon.spawn_background(move |client, tx| {
            let result = client
                .set_session_permission(
                    chat_id.as_str(),
                    selected,
                    selected == blora_policy::PermissionMode::Yolo,
                )
                .map(|_| "权限已更新".to_owned())
                .map_err(|error| error.to_string());
            let message = result.map_err(|error| format!("侧聊权限切换失败：{error}"));
            let _ = tx.send(Reply::AsyncJob {
                tag: if message.is_ok() {
                    "permission_ok"
                } else {
                    "permission_err"
                },
                message,
                session: Some(chat_id.clone()),
                payload: Some(serde_json::json!({ "mode": selected.as_str() })),
            });
        });
        *status = crate::traffic_controls::commit_side_mode(previous, selected, *permission, right);
        false
    }
}

fn apply_daemon_picker_permission(
    daemon: &MainDaemon,
    active_session: Option<&SessionId>,
    main_owner: bool,
    input: crate::traffic_controls::PickerInput<'_>,
    dialog: &mut Option<crate::view::PermissionDialog>,
    current: blora_policy::PermissionMode,
    permission: &mut blora_policy::PermissionMode,
    right: &mut crate::right_panel::RightPanel,
    confirmed: &mut blora_policy::PermissionMode,
    preferences: &dyn crate::display_preferences::DisplayPreferencesBackend,
    status: &mut String,
) -> bool {
    let crate::traffic_controls::PermissionPickerOutcome::Applied { next, .. } =
        crate::traffic_controls::handle_permission_picker(input, dialog, current, main_owner)
    else {
        return false;
    };
    apply_daemon_permission_change(
        Some(daemon),
        active_session,
        main_owner,
        *permission,
        right.side_permission(*permission),
        next,
        permission,
        right,
        confirmed,
        preferences,
        status,
    )
}

fn daemon_submit_confirmed(
    permission: blora_policy::PermissionMode,
    confirmed: blora_policy::PermissionMode,
) -> bool {
    permission == blora_policy::PermissionMode::Yolo
        && confirmed == blora_policy::PermissionMode::Yolo
}

fn take_startup_status(
    permission_warning: &mut Option<String>,
    passport_error: &mut Option<String>,
    interrupted: bool,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(warning) = permission_warning.take() {
        parts.push(warning);
    }
    if let Some(error) = passport_error.take() {
        parts.push(error);
    }
    if interrupted {
        parts.push("中断结果未知；请使用 /recovery 核对历史与外部副作用".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

#[allow(clippy::too_many_arguments)]
fn commit_daemon_routing(
    daemon: &MainDaemon,
    right: &mut crate::right_panel::RightPanel,
    session: Option<SessionId>,
    workspace: &str,
    provider: String,
    model: String,
    status: &mut String,
) -> Result<(), String> {
    let provider = provider.trim().to_owned();
    let model = model.trim().to_owned();
    if provider.is_empty() || model.is_empty() {
        *status = "未能记住模型选择：供应商与模型必须都已选择".to_owned();
        return Err("未能记住模型选择：供应商与模型必须都已选择".to_owned());
    }
    if matches!(right.control_owner, crate::right_panel::ControlOwner::Main) {
        let _ = daemon.commands.try_send(Command::CommitRouting {
            session,
            workspace: workspace.to_owned(),
            provider,
            model,
        });
        return Ok(());
    }
    let Some(chat) = right.control_chat() else {
        *status = "侧聊会话不可用，模型路由切换失败".to_owned();
        return Err("侧聊会话不可用，模型路由切换失败".to_owned());
    };
    let chat_id = chat.id.clone();
    if let Some(chat) = right.chat.as_mut().filter(|chat| chat.id == chat_id) {
        chat.set_route(model.clone(), provider.clone());
    }
    let route_provider = provider.clone();
    let route_model = model.clone();
    daemon.spawn_background(move |client, tx| {
        let result = client
            .set_session_routing(chat_id.as_str(), &route_provider, &route_model)
            .map(|_| ())
            .map_err(|error| format!("侧聊模型路由切换失败：{error}"));
        let _ = tx.send(Reply::AsyncJob {
            tag: if result.is_ok() {
                "side_route_ok"
            } else {
                "side_route_err"
            },
            message: result.map(|()| "侧聊路由已更新".to_owned()),
            session: Some(chat_id),
            payload: Some(serde_json::json!({ "provider": route_provider, "model": route_model })),
        });
    });
    *status = format!(
        "侧聊已切换为 {} / {}",
        crate::view::pretty_route_id(&provider),
        crate::view::display_model_name(&model, &provider)
    );
    Ok(())
}

fn dispatch_daemon_crew_route(
    daemon: &MainDaemon,
    right: &mut crate::right_panel::RightPanel,
    session: Option<SessionId>,
    workspace: &str,
    model: String,
    status: &mut String,
) -> Result<(), String> {
    if matches!(right.control_owner, crate::right_panel::ControlOwner::Main) {
        return match session {
            Some(id) => daemon
                .commands
                .try_send(Command::CrewRoute {
                    session: id,
                    model,
                    workspace: Some(workspace.to_owned()),
                })
                .map_err(text),
            None => daemon
                .commands
                .try_send(Command::CommitRouting {
                    session: None,
                    workspace: workspace.to_owned(),
                    provider: "crewrouter".to_owned(),
                    model,
                })
                .map_err(text),
        };
    }
    let Some(chat) = right.control_chat() else {
        *status = "侧聊会话不可用，CrewRouter 路由切换失败".to_owned();
        return Err("侧聊会话不可用，CrewRouter 路由切换失败".to_owned());
    };
    let chat_id = chat.id.clone();
    let result = (|| -> Result<String, String> {
        let status = crate::provider_dialog::apply_crew_route(&model)?;
        daemon
            .client
            .set_session_routing(chat_id.as_str(), "crewrouter", &model)
            .map_err(|error| format!("侧聊 CrewRouter 路由同步失败：{error}"))?;
        Ok(status)
    })();
    match result {
        Ok(message) => {
            if let Some(chat) = right.chat.as_mut().filter(|chat| chat.id == chat_id) {
                chat.set_route(model, "crewrouter".to_owned());
            }
            *status = message;
            Ok(())
        }
        Err(error) => {
            *status = error.clone();
            Err(error)
        }
    }
}

impl Ui {
    pub(crate) fn set_permission_startup_warning(&mut self, warning: String) {
        self.pending_permission_warning = Some(warning);
    }

    pub(crate) fn set_passport_startup_error(&mut self, error: String) {
        self.pending_passport_error = Some(error);
    }

    pub(crate) fn clear_permission_startup_warning(&mut self) {
        self.pending_permission_warning = None;
    }

    fn apply_permission_result(&mut self, changed: bool, main_owner: bool) {
        if main_owner && changed {
            self.clear_permission_startup_warning();
        }
    }

    /// Cached workspace default from the worker. `None` means the daemon has
    /// not answered for this workspace yet; `Some(None)` means no default.
    pub(crate) fn workspace_default_for(
        &self,
        workspace: &str,
    ) -> Option<Option<(String, String)>> {
        self.workspace_default
            .as_ref()
            .filter(|(key, _)| key == workspace)
            .map(|(_, default)| default.clone())
    }

    pub(crate) fn confirm_exit(&self) -> Option<usize> {
        self.confirm_exit.then_some(self.confirm_exit_selected)
    }

    fn dispatch_git(
        &mut self,
        daemon: &MainDaemon,
        id: SessionId,
        request: git::Request,
        dialog: Option<&mut crate::view::GitDialog>,
    ) -> Result<(), String> {
        self.git.dispatch(&daemon.commands, id, request, dialog)
    }

    fn open_settings(
        &mut self,
        daemon: &MainDaemon,
        dialogs: &mut DaemonDialogTargets<'_, '_, '_>,
    ) {
        dialogs
            .dialog_stack
            .activate(crate::dialogs::DialogId::Settings);
        let mut dialog = crate::view::SettingsDialog::with_daemon(0, daemon.client.endpoint());
        dialog.daemon.loading = true;
        *dialogs.settings_dialog = Some(dialog);
        let _ = self.dispatch(daemon, Command::DaemonStatus);
        let _ = self.dispatch(daemon, Command::NetworkStatus(None));
        let _ = self.dispatch(daemon, Command::ShadowPreferences);
        if !self.settings_loaded {
            let _ = self.dispatch(daemon, Command::LoadSettings);
        }
    }

    fn apply_daemon_action(
        &mut self,
        daemon: &MainDaemon,
        action: crate::settings::DaemonAction,
        settings: &mut Option<crate::view::SettingsDialog>,
        workspace: &std::path::Path,
    ) {
        let Some(dialog) = settings.as_mut() else {
            return;
        };
        dialog.daemon.error = None;
        dialog.daemon.loading = true;
        let command = match action {
            crate::settings::DaemonAction::Refresh => Command::DaemonStatus,
            crate::settings::DaemonAction::SetShadowEvaluation(enabled) => {
                Command::SetShadowEvaluation(enabled)
            }
            crate::settings::DaemonAction::LabelShadowEvaluation {
                candidate_id,
                verdict,
            } => Command::LabelShadowEvaluation(candidate_id, verdict),
            crate::settings::DaemonAction::Restart => {
                Command::RestartDaemon(workspace.to_path_buf())
            }
            crate::settings::DaemonAction::Stop { stop_running } => {
                Command::StopDaemon { stop_running }
            }
        };
        let _ = self.dispatch(daemon, command);
    }

    pub fn dispatch(&mut self, daemon: &MainDaemon, command: Command) -> Result<(), String> {
        let switching = matches!(
            &command,
            Command::Select(_) | Command::Create(..) | Command::CreateAt { .. }
        );
        let exiting = matches!(&command, Command::Exit(..));
        let browsing = matches!(&command, Command::Browse(..));
        if browsing && self.browsing {
            return Err("正在读取目录".into());
        }
        daemon.commands.try_send(command).map_err(text)?;
        self.switching |= switching;
        self.exiting |= exiting;
        self.browsing |= browsing;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn drain(
        &mut self,
        daemon: &MainDaemon,
        input: &mut String,
        sessions: &mut Vec<SessionSummary>,
        index: &mut usize,
        cached: &mut Option<(SessionId, SessionProjection)>,
        status: &mut String,
        notice: &mut Option<String>,
        settings_dialog: &mut Option<crate::view::SettingsDialog>,
        mcp_dialog: &mut Option<crate::view::McpDialog>,
        right: &mut crate::right_panel::RightPanel,
        sidebar: &mut crate::view::SidebarState,
        context: &mut Option<crate::view::ContextDialog>,
        git_dialog: &mut Option<crate::view::GitDialog>,
        git_status: &mut Option<crate::view::GitStatusInfo>,
        provider_override: &mut String,
        model_override: &mut String,
    ) -> DrainResult {
        let mut changed = false;
        let mut sessions_changed = false;
        let mut projection_resync_required = false;
        if let Some(dialog) = settings_dialog.as_mut() {
            if dialog.page == crate::update_settings::PAGE {
                if let Some(request) = dialog.update_page.pending_request.take() {
                    let _ = self.dispatch(daemon, Command::UpdateRun(request));
                } else if !dialog.update_page.refreshed_once {
                    dialog.update_page.refreshed_once = true;
                    let _ = self.dispatch(daemon, Command::UpdateRefresh);
                }
            }
        }
        loop {
            match daemon.replies.try_recv() {
                Ok(Reply::View(update)) => {
                    changed = true;
                    let ViewUpdate {
                        sessions: list,
                        active,
                        projection,
                        projection_base,
                        projection_events,
                        approvals,
                        interrupted,
                        recovery_blocked,
                        running,
                        agent_error,
                        sessions_dirty,
                        workspace_default,
                    } = *update;
                    self.workspace_default = workspace_default;
                    self.switching = false;
                    let target = list
                        .as_ref()
                        .and_then(|rows| rows.iter().position(|row| row.id == active))
                        .or_else(|| {
                            self.active
                                .as_ref()
                                .filter(|id| **id == active)
                                .map(|_| *index)
                        });
                    if let Some(target) = target {
                        if self.active.as_ref() != Some(&active) {
                            self.active = Some(active.clone());
                            self.recovery_review = None;
                            self.confirmation = None;
                            self.revisions.clear();
                            self.git = git::Ui::default();
                            *git_dialog = None;
                            *git_status = None;
                            *context = None;
                            *mcp_dialog = None;
                            let agents_open = right.agents_focused();
                            right.cancel_daemon_chat(Some(&daemon.client));
                            *right = crate::right_panel::RightPanel::default();
                            if agents_open {
                                right.open_agents(true);
                            }
                            sidebar.set_drawer(crate::view::MobileDrawer::None);
                            *cached = None;
                            *notice = None;
                            status.clear();
                            if let Some(startup_status) = take_startup_status(
                                &mut self.pending_permission_warning,
                                &mut self.pending_passport_error,
                                interrupted,
                            ) {
                                *status = startup_status;
                            }
                        }
                        *index = target;
                        if let Some(list) = list {
                            if sessions_dirty {
                                sessions_changed = true;
                            }
                            *sessions = list;
                        }
                        if let Some(projection) = projection {
                            *cached = Some((active, projection));
                        } else if let Some(base) = projection_base {
                            let applies = cached.as_ref().is_some_and(|(id, current)| {
                                *id == active && current.last_sequence == base
                            });
                            if applies {
                                if let Some((_, current)) = cached.as_mut() {
                                    let mut valid = true;
                                    let mut expected = base.saturating_add(1);
                                    for event in &projection_events {
                                        if event.session_id != active
                                            || event.sequence != expected
                                            || current.apply(event).is_err()
                                        {
                                            valid = false;
                                            break;
                                        }
                                        expected = expected.saturating_add(1);
                                    }
                                    if !valid {
                                        *cached = None;
                                        projection_resync_required = true;
                                    }
                                }
                            } else if !projection_events.is_empty() {
                                *cached = None;
                                projection_resync_required = true;
                            }
                            if cached.is_some() {
                                right.mark_chat_projection_dirty_for_session(&active);
                            }
                        }
                        right.set_agent_control_error(agent_error);
                        self.approvals = approvals;
                        if interrupted && !self.interrupted && !status.contains("中断结果未知")
                        {
                            *status = "中断结果未知；请使用 /recovery 核对历史与外部副作用".into();
                        }
                        self.interrupted = interrupted;
                        self.recovery_blocked = recovery_blocked;
                        self.running = running;
                        self.switching = false;
                    }
                }
                Ok(Reply::RejectedInput(id, prompt, error)) => {
                    changed = true;
                    *status = error;
                    if self.active.as_ref() == Some(&id) && input.is_empty() {
                        *input = prompt;
                    } else {
                        *notice = Some(format!("未确认发送 · {id}\n{prompt}"));
                    }
                }
                Ok(Reply::AsyncJob {
                    tag,
                    message,
                    session,
                    payload,
                }) => match (tag, message) {
                    ("permission_ok", Ok(_)) => {}
                    ("permission_ok", Err(error)) | ("permission_err", Err(error)) => {
                        *status = error;
                        changed = true;
                    }
                    ("side_route_ok", Ok(_)) => {
                        if let (Some(sid), Some(model)) = (
                            session,
                            payload
                                .as_ref()
                                .and_then(|p| p.get("model"))
                                .and_then(|v| v.as_str()),
                        ) {
                            if let Some(chat) = right.chat.as_mut().filter(|chat| chat.id == sid) {
                                if let Some(provider) = payload
                                    .as_ref()
                                    .and_then(|p| p.get("provider"))
                                    .and_then(|v| v.as_str())
                                {
                                    chat.set_route(model.to_owned(), provider.to_owned());
                                }
                            }
                        }
                        changed = true;
                    }
                    ("side_chat_created", Ok(id)) => {
                        match SessionId::parse(&id) {
                            Ok(sid) => {
                                let workspace_path = payload
                                    .as_ref()
                                    .and_then(|p| p.get("workspace"))
                                    .and_then(|v| v.as_str())
                                    .map(std::path::PathBuf::from)
                                    .unwrap_or_else(|| {
                                        active_session_workspace(sessions, self.active.as_ref())
                                    });
                                right.finish_daemon_chat_created(sid, &workspace_path);
                            }
                            Err(error) => right.set_daemon_chat_error(error.to_string()),
                        }
                        changed = true;
                    }
                    ("side_chat_created", Err(error)) => {
                        right.set_daemon_chat_error(error);
                        changed = true;
                    }
                    (_, Err(error)) => {
                        *status = error;
                        changed = true;
                    }
                    _ => {}
                },
                Ok(Reply::Status(message)) => {
                    changed = true;
                    if right.editor_focused() {
                        right.set_editor_message(message.clone());
                    }
                    *status = message;
                    self.switching = false;
                    self.browsing = false;
                }
                Ok(Reply::CrewRouted(model_id, result)) => {
                    changed = true;
                    match result {
                        Ok(message) => {
                            *provider_override = "crewrouter".to_owned();
                            *model_override = model_id;
                            *status = message;
                        }
                        Err(error) => {
                            *status = format!("切换 CrewRouter 模型失败：{error}");
                        }
                    }
                }
                Ok(Reply::Panel(message)) => {
                    changed = true;
                    *notice = Some(message);
                }
                Ok(Reply::WebStatus(id, result)) => {
                    if let Some(dialog) = settings_dialog.as_mut()
                        && dialog.web_session.as_ref() == Some(&id)
                        && dialog.web_status.is_none()
                    {
                        dialog.finish_web(result);
                        changed = true;
                    }
                }
                Ok(Reply::SettingsSnapshot(value)) => {
                    changed = true;
                    self.settings_loaded = true;
                    if provider_override.is_empty()
                        && let Some(provider) = value["provider"].as_str()
                        && !provider.is_empty()
                        && provider != "-"
                    {
                        *provider_override = provider.to_owned();
                    }
                    if model_override.is_empty()
                        && let Some(model) = value["model"].as_str()
                        && !model.is_empty()
                        && model != "-"
                    {
                        *model_override = model.to_owned();
                    }
                }
                Ok(Reply::DaemonStatus(result)) => {
                    changed = true;
                    if let Some(dialog) = settings_dialog.as_mut() {
                        dialog.daemon.loading = false;
                        match *result {
                            Ok(status) => {
                                dialog.daemon.error = None;
                                dialog.daemon.active_runs = status.active_runs.len();
                                dialog.daemon.waiting_sessions = status.waiting_sessions.len();
                                dialog.daemon.interrupted_requests =
                                    status.interrupted_requests.len();
                                if let Some(network) = status.network {
                                    if let Some(bind) = network.bind {
                                        dialog.daemon.bind_address = bind;
                                    }
                                    if let Some(scope) = network.listen_scope {
                                        dialog.daemon.listen_scope = scope;
                                    }
                                    if let Some(auth_required) = network.auth_required {
                                        dialog.daemon.auth_required = auth_required;
                                    }
                                    dialog.daemon.lan_urls = network.lan_urls;
                                }
                            }
                            Err(error) => dialog.daemon.error = Some(error),
                        }
                    }
                }
                Ok(Reply::GithubWorkflow(id, kind, result)) => {
                    if let Some(dialog) = settings_dialog.as_mut()
                        && dialog.github_editor.session.as_ref() == Some(&id)
                    {
                        dialog.github_editor.finish(kind, result);
                        changed = true;
                    }
                }
                Ok(Reply::NetworkStatus(result)) => {
                    changed = true;
                    if let Some(dialog) = settings_dialog.as_mut() {
                        dialog.finish_network(result);
                    }
                }
                Ok(Reply::NetworkAction(result)) => {
                    changed = true;
                    if let Some(dialog) = settings_dialog.as_mut() {
                        dialog.finish_network_action(result);
                    }
                }
                Ok(Reply::ShadowPreferences(result)) => {
                    changed = true;
                    if let Some(dialog) = settings_dialog.as_mut() {
                        match result.as_ref() {
                            Ok(preferences) => {
                                dialog.daemon.permission_shadow_evaluation =
                                    preferences.permission_shadow_evaluation;
                                dialog.daemon.shadow_evaluations =
                                    preferences.permission_shadow_evaluations.clone();
                            }
                            Err(error) => dialog.daemon.error = Some(error.clone()),
                        }
                    }
                }
                Ok(Reply::DaemonRestarted(result)) => {
                    changed = true;
                    match result {
                        Ok(()) => {
                            if let Some(dialog) = settings_dialog.as_mut() {
                                dialog.daemon.loading = false;
                                dialog.daemon.error = None;
                                dialog.network_status = None;
                                dialog.network_editor = Default::default();
                            }
                            let _ = self.dispatch(daemon, Command::NetworkStatus(None));
                            *status = "daemon 已重启，已自动重新连接".to_owned();
                        }
                        Err(error) => {
                            if let Some(dialog) = settings_dialog.as_mut() {
                                dialog.daemon.loading = false;
                                dialog.daemon.error = Some(error.clone());
                            }
                            *status = error;
                        }
                    }
                }
                Ok(Reply::UpdateStatus(result)) => {
                    changed = true;
                    if let Some(dialog) = settings_dialog.as_mut() {
                        dialog.apply_update_status_refresh((*result).clone());
                    }
                }
                Ok(Reply::UpdateRunResult {
                    message,
                    status: new_status,
                    restart_like,
                }) => {
                    changed = true;
                    if let Some(dialog) = settings_dialog.as_mut() {
                        dialog.apply_update_config_result(*new_status);
                    }
                    match message {
                        Ok(msg) => {
                            *status = msg.clone();
                            *notice = Some(msg);
                            if restart_like {
                                let _ = self.dispatch(daemon, Command::Refresh);
                            }
                        }
                        Err(err) => {
                            *status = err.clone();
                            if let Some(dialog) = settings_dialog.as_mut() {
                                dialog.update_page.error = Some(err);
                            }
                        }
                    }
                }
                Ok(Reply::DaemonStopped(result)) => {
                    changed = true;
                    match result {
                        Ok(()) => {
                            return DrainResult {
                                exit: true,
                                changed: true,
                                sessions_changed,
                                projection_resync_required,
                            };
                        }
                        Err(error) => {
                            if let Some(dialog) = settings_dialog.as_mut() {
                                dialog.daemon.loading = false;
                                dialog.daemon.error = Some(error.clone());
                            }
                            *status = error;
                        }
                    }
                }
                Ok(Reply::GitPanel(id, result)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) && !self.switching {
                        self.git.finish(git_dialog, git_status, *result, status);
                    } else {
                        self.git.discard_stale_reply();
                    }
                }
                Ok(Reply::GitIndicator(id, info)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) && !self.switching {
                        *git_status = info;
                    }
                }
                Ok(Reply::McpStatus(id, result)) => {
                    if self.active.as_ref() == Some(&id) && !self.switching {
                        if let Some(dialog) = mcp_dialog.as_mut() {
                            match result {
                                Ok(payload) => {
                                    let servers = payload
                                        .servers
                                        .get("servers")
                                        .and_then(serde_json::Value::as_array)
                                        .map(|items| {
                                            items
                                                .iter()
                                                .map(crate::view::McpServerView::from_daemon_json)
                                                .collect::<Vec<_>>()
                                        })
                                        .unwrap_or_default();
                                    let metrics = payload
                                        .metrics
                                        .as_ref()
                                        .map(crate::view::McpMetricsView::from_daemon_json);
                                    dialog.finish_refresh(servers, metrics);
                                }
                                Err(error) => dialog.finish_refresh_error(error),
                            }
                            changed = true;
                        }
                    }
                }
                Ok(Reply::Usage(id, activity)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) {
                        *context = Some(crate::view::ContextDialog {
                            scroll: 0,
                            page: 1,
                            range: 0,
                            fullscreen: false,
                            minimized: false,
                            activity,
                        });
                    }
                }
                Ok(Reply::Directory(id, result)) => {
                    changed = true;
                    self.browsing = false;
                    if self.active.as_ref() == Some(&id) && !self.switching {
                        match result {
                            Ok(listing) => {
                                let path = listing.path.clone();
                                right.show_daemon_directory(listing);
                                sidebar.set_drawer(crate::view::MobileDrawer::Right);
                                *status = format!(
                                    "文件 /{path} · ↑/↓ 选择 · Enter 打开 · Backspace 上一级 · Esc 返回"
                                );
                            }
                            Err(error) => *status = error,
                        }
                    }
                }
                Ok(Reply::Document(id, path, contents, revision)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) && !self.switching {
                        let known = right.daemon_has_document(std::path::Path::new(&path));
                        if right.open_daemon_document(std::path::PathBuf::from(&path), contents) {
                            if !known {
                                self.revisions.insert(path.clone(), revision);
                            }
                            sidebar.set_drawer(crate::view::MobileDrawer::Right);
                            *status =
                                format!("编辑 {path} · Ctrl+S 保存 · Ctrl+Tab 切换 · Esc 返回");
                            if path == crate::view::MCP_CONFIG_PATH {
                                *mcp_dialog = None;
                            }
                        } else {
                            *status = if path == crate::view::MCP_CONFIG_PATH {
                                format!("无法打开 {path}：已达到打开文件数量上限")
                            } else {
                                "已达到打开文件数量上限".into()
                            };
                        }
                    }
                }
                Ok(Reply::Media(id, path, bytes)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) && !self.switching {
                        if right.open_daemon_media(std::path::PathBuf::from(&path), bytes) {
                            sidebar.set_drawer(crate::view::MobileDrawer::Right);
                            status.clear();
                        } else {
                            *status = format!("无法打开媒体文件：{path}");
                        }
                    }
                }
                Ok(Reply::Saved(id, path, contents, revision)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) {
                        right.save_daemon_document(std::path::Path::new(&path), contents);
                        right.set_editor_message(format!("已保存 {path}"));
                        self.revisions.insert(path.clone(), revision);
                        *status = format!("已保存 {path}");
                    }
                }
                Ok(Reply::RecoveryReview(id, request, evidence)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) {
                        self.recovery_review = Some((id, request));
                        *status =
                            "核对历史、工具、工作区和外部系统；完成后输入 /recovery confirm".into();
                        *notice = Some(evidence);
                    }
                }
                Ok(Reply::ExitRejected(message)) => {
                    changed = true;
                    self.exiting = false;
                    *status = message;
                }
                Ok(Reply::Exited) => {
                    return DrainResult {
                        exit: true,
                        changed: true,
                        sessions_changed,
                        projection_resync_required,
                    };
                }
                Err(mpsc::TryRecvError::Empty) => {
                    return DrainResult {
                        exit: false,
                        changed,
                        sessions_changed,
                        projection_resync_required,
                    };
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return DrainResult {
                        exit: true,
                        changed: true,
                        sessions_changed,
                        projection_resync_required,
                    };
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn poll_side_chat_open(
        &mut self,
        daemon: &MainDaemon,
        right: &mut crate::right_panel::RightPanel,
        sessions: &[SessionSummary],
    ) {
        if right.take_daemon_chat_open_request() {
            let workspace = active_session_workspace(sessions, self.active.as_ref());
            let workspace_path = workspace.display().to_string();
            daemon.spawn_background(move |client, tx| {
                let result = client
                    .create_side_session(&workspace_path)
                    .map_err(|error| format!("无法创建侧聊会话：{error}"));
                match result {
                    Ok(value) => {
                        let id = value
                            .get("id")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .ok_or_else(|| "daemon 未返回侧聊会话 ID".to_owned());
                        match id {
                            Ok(id) => {
                                let _ = tx.send(Reply::AsyncJob {
                                    tag: "side_chat_created",
                                    message: Ok(id),
                                    session: None,
                                    payload: Some(serde_json::json!({
                                        "workspace": workspace.display().to_string()
                                    })),
                                });
                            }
                            Err(error) => {
                                let _ = tx.send(Reply::AsyncJob {
                                    tag: "side_chat_created",
                                    message: Err(error),
                                    session: None,
                                    payload: None,
                                });
                            }
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Reply::AsyncJob {
                            tag: "side_chat_created",
                            message: Err(error),
                            session: None,
                            payload: None,
                        });
                    }
                }
            });
        }
    }

    pub fn event(
        &mut self,
        daemon: &MainDaemon,
        event: crossterm::event::Event,
        hits: &crate::view::HitMap,
        input: &mut String,
        status: &mut String,
        notice: &mut Option<String>,
        scroll: &mut usize,
        sidebar: &mut crate::view::SidebarState,
        picker: &mut Option<crate::session_picker::SessionPicker>,
        coordinator: &crate::session_picker::PickerCoordinator,
        sessions: &[SessionSummary],
        menu: &mut Option<crate::view::ModeMenu>,
        projection: Option<&SessionProjection>,
        question: &mut Option<crate::question::QuestionForm>,
        workspace: &std::path::Path,
        permission: &mut blora_policy::PermissionMode,
        right: &mut crate::right_panel::RightPanel,
        context: &mut Option<crate::view::ContextDialog>,
        git_dialog: &mut Option<crate::view::GitDialog>,
        slash_selected: &mut usize,
        mut dialogs: DaemonDialogTargets<'_, '_, '_>,
    ) {
        use crate::view::{HintAction, Hit, MODE_OPTIONS, MobileDrawer};
        use crossterm::event::{
            Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
        };
        if self.exiting {
            return;
        }
        let quit = crate::global_quit(&event);
        if !quit
            && !self.confirm_exit
            && question.is_none()
            && let Some(close) = crate::mcp_dialog_actions::handle_event(
                dialogs.top_dialog,
                &event,
                hits,
                dialogs.mcp_dialog,
            )
        {
            if close {
                *dialogs.mcp_dialog = None;
                return;
            }
            let active = self.active.clone();
            let mut refresh_error = None;
            let mut open_error = None;
            if let Some(dialog) = dialogs.mcp_dialog.as_mut() {
                if dialog.refresh_requested {
                    dialog.refresh_requested = false;
                    dialog.begin_refresh();
                    match active.clone() {
                        Some(id) => {
                            if let Err(error) = self.dispatch(daemon, Command::McpStatus(id)) {
                                refresh_error = Some(error);
                            }
                        }
                        None => refresh_error = Some("当前没有活动会话".into()),
                    }
                }
                if dialog.open_config_requested {
                    dialog.open_config_requested = false;
                    match active.clone() {
                        Some(id) => {
                            if let Err(error) = self.dispatch(
                                daemon,
                                Command::Open(id, crate::view::MCP_CONFIG_PATH.to_owned()),
                            ) {
                                open_error = Some(error);
                            }
                        }
                        None => *status = "当前没有活动会话".into(),
                    }
                }
                if let Some(error) = refresh_error {
                    dialog.finish_refresh_error(error);
                }
            }
            if let Some(error) = open_error {
                *status = error;
            }
            return;
        }
        if !quit && !self.confirm_exit && question.is_none() {
            let side_chat = right.chat.as_ref().map(|chat| (&chat.id, &chat.projection));
            if route_tool_event(
                &event,
                hits,
                projection,
                side_chat,
                ToolDialogTargets {
                    stack: &mut *dialogs.dialog_stack,
                    dialog: &mut *dialogs.tool_dialog,
                    detail: &mut *dialogs.tool_detail_dialog,
                },
            ) {
                return;
            }
        }
        if let Event::Mouse(mouse) = &event
            && mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && !quit
            && !self.confirm_exit
        {
            let raw_hit = hits.hit(mouse.column, mouse.row);
            if question.is_none()
                && dialogs.top_dialog.is_none()
                && raw_hit == Some(Hit::TranscriptJumpBottom)
            {
                *scroll = 0;
                return;
            }
            if let Some(Hit::Image(target)) = raw_hit.clone()
                && question.is_none()
                && dialogs.top_dialog.is_none()
            {
                if target.kind == crate::view::ImageKind::Video {
                    match crate::video::open_external(&target.path) {
                        Ok(()) => *status = format!("正在打开视频：{}", target.label),
                        Err(error) => *status = error,
                    }
                } else {
                    *dialogs.image_zoom = Some(crate::view::ImageZoomDialog::new(target));
                    dialogs
                        .dialog_stack
                        .activate(crate::dialogs::DialogId::ImageZoom);
                }
                return;
            }
        }
        if let Some(guide) = dialogs.onboarding.as_mut()
            && dialogs.top_dialog == Some(crate::dialogs::DialogId::Onboarding)
        {
            let outcome = guide.event(event, dialogs.logged_in);
            match outcome {
                crate::onboarding::Outcome::Stay => {}
                crate::onboarding::Outcome::Close => {
                    *dialogs.onboarding = None;
                    *status = "引导已关闭，未保存完成状态；/onboarding 可重开".to_owned();
                }
                crate::onboarding::Outcome::Finish => {
                    match dialogs
                        .display_preferences
                        .complete_onboarding(crate::onboarding::VERSION)
                    {
                        Ok(()) => {
                            *dialogs.onboarding = None;
                            *status = "引导完成".to_owned();
                        }
                        Err(error) => {
                            guide.error(format!("保存引导失败：{error}"));
                        }
                    }
                }
                crate::onboarding::Outcome::Quit => {
                    self.confirm_exit = true;
                    self.confirm_exit_selected = 1;
                }
            }
            return;
        }
        if !quit && !self.confirm_exit && question.is_none() {
            let hit_for_dialog = match &event {
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                    hits.hit(mouse.column, mouse.row)
                }
                _ => None,
            };
            let key_event_for_dialog = match &event {
                Event::Key(key) if key.kind == KeyEventKind::Press => Some(*key),
                _ => None,
            };
            let key_for_dialog = key_event_for_dialog.map(|key| key.code);
            let paste_for_dialog = match &event {
                Event::Paste(text) => Some(text.as_str()),
                _ => None,
            };
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::ImageZoom) {
                match hit_for_dialog.as_ref() {
                    Some(
                        crate::view::Hit::TrafficOpenBrowser
                        | crate::view::Hit::ImageZoomToggleFullscreen,
                    ) => toggle_image_zoom_fullscreen(dialogs.image_zoom),
                    _ => {
                        close_image_zoom_event(&event, dialogs.image_zoom);
                    }
                }
                return;
            }
            let traffic = match hit_for_dialog.as_ref() {
                Some(Hit::TrafficClose) => Some(0u8),
                Some(Hit::TrafficMinimize) => Some(1u8),
                Some(Hit::TrafficOpenBrowser) => Some(2u8),
                _ => None,
            };
            if let Some(traffic) = traffic {
                macro_rules! window_control {
                    ($slot:expr) => {{
                        match traffic {
                            0 => *$slot = None,
                            1 => {
                                if let Some(dialog) = $slot.as_mut() {
                                    crate::traffic_controls::apply_window_action(
                                        crate::traffic_controls::WindowAction::Minimize,
                                        &mut dialog.minimized,
                                        &mut dialog.fullscreen,
                                    );
                                }
                            }
                            _ => {
                                if let Some(dialog) = $slot.as_mut() {
                                    crate::traffic_controls::apply_window_action(
                                        crate::traffic_controls::WindowAction::ToggleFullscreen,
                                        &mut dialog.minimized,
                                        &mut dialog.fullscreen,
                                    );
                                }
                            }
                        }
                    }};
                }
                match dialogs.top_dialog {
                    Some(crate::dialogs::DialogId::Settings) => {
                        if traffic == 0 {
                            *dialogs.settings_dialog = None;
                        }
                    }
                    Some(crate::dialogs::DialogId::Provider) => {
                        window_control!(dialogs.provider_dialog);
                    }
                    Some(crate::dialogs::DialogId::AddProvider) => {
                        window_control!(dialogs.add_dialog);
                    }
                    Some(crate::dialogs::DialogId::Theme) => {
                        if traffic == 0 {
                            if let Some(dialog) = dialogs.theme_dialog.take() {
                                crate::cancel_theme_dialog(&dialog);
                            }
                        } else if let Some(dialog) = dialogs.theme_dialog.as_mut() {
                            let action = if traffic == 1 {
                                crate::traffic_controls::WindowAction::Minimize
                            } else {
                                crate::traffic_controls::WindowAction::ToggleFullscreen
                            };
                            crate::traffic_controls::apply_window_action(
                                action,
                                &mut dialog.minimized,
                                &mut dialog.fullscreen,
                            );
                        }
                    }
                    Some(crate::dialogs::DialogId::Connect) => {
                        if traffic == 0 {
                            // The red close button closes the connection center
                            // outright; step-level Esc presses stay in the dialog.
                            *dialogs.connect_dialog = None;
                            *status = "已关闭 CrewRouter 连接".to_owned();
                        } else if let Some(dialog) = dialogs.connect_dialog.as_mut() {
                            let action = if traffic == 1 {
                                crate::traffic_controls::WindowAction::Minimize
                            } else {
                                crate::traffic_controls::WindowAction::ToggleFullscreen
                            };
                            crate::traffic_controls::apply_window_action(
                                action,
                                &mut dialog.minimized,
                                &mut dialog.fullscreen,
                            );
                        }
                    }
                    Some(crate::dialogs::DialogId::Permission) => {
                        window_control!(dialogs.permission_dialog);
                    }
                    Some(crate::dialogs::DialogId::Harness) => {
                        window_control!(dialogs.harness_dialog);
                    }
                    Some(crate::dialogs::DialogId::Project) => {
                        window_control!(dialogs.project_picker);
                    }
                    Some(crate::dialogs::DialogId::Folder) => {
                        window_control!(dialogs.folder_picker);
                    }
                    Some(crate::dialogs::DialogId::Session) => {
                        window_control!(picker);
                    }
                    Some(crate::dialogs::DialogId::Mode) => {
                        window_control!(menu);
                    }
                    Some(crate::dialogs::DialogId::Context) => {
                        window_control!(context);
                    }
                    Some(crate::dialogs::DialogId::Mcp) => {
                        window_control!(dialogs.mcp_dialog);
                    }
                    Some(crate::dialogs::DialogId::Tool) => {
                        window_control!(dialogs.tool_dialog);
                    }
                    Some(crate::dialogs::DialogId::ToolDetail) => {
                        window_control!(dialogs.tool_detail_dialog);
                    }
                    _ => {}
                }
                if dialogs
                    .top_dialog
                    .is_some_and(|id| id != crate::dialogs::DialogId::Git)
                {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::AddProvider)
                && let Some(dialog) = dialogs.add_dialog.as_mut()
            {
                if let Some(key) = key_event_for_dialog {
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(text) = crate::read_clipboard_text() {
                            crate::add_provider::paste_text(dialog, &text);
                        }
                        return;
                    }
                    match dialogs
                        .provider_jobs
                        .handle_add_key(dialog, key, dialogs.scope)
                    {
                        crate::add_provider::KeyOutcome::Stay => {}
                        crate::add_provider::KeyOutcome::Close => *dialogs.add_dialog = None,
                        crate::add_provider::KeyOutcome::OpenBrowser(url) => {
                            blora_runtime::open_url(&url)
                        }
                        crate::add_provider::KeyOutcome::Saved(saved) => {
                            *status = crate::accept_saved_provider(
                                saved,
                                dialogs.provider,
                                dialogs.model,
                                dialogs.provider_dialog,
                                dialogs.logged_in,
                                None,
                                None,
                                None,
                            );
                            *dialogs.add_dialog = None;
                            let provider = dialogs.provider.clone();
                            let model = dialogs.model.clone();
                            if !provider.trim().is_empty() && !model.trim().is_empty() {
                                let workspace_key =
                                    crate::slash_support::workspace_preference_key(workspace);
                                let _ = commit_daemon_routing(
                                    daemon,
                                    right,
                                    self.active.clone(),
                                    &workspace_key,
                                    provider,
                                    model,
                                    status,
                                );
                            }
                        }
                        crate::add_provider::KeyOutcome::ModelConnected(message) => {
                            *dialogs.add_dialog = None;
                            finish_model_connect(&mut dialogs, message, status);
                        }
                    }
                    return;
                }
                if let Some(text) = paste_for_dialog {
                    crate::add_provider::paste_text(dialog, text);
                    return;
                }
                if let Some(crate::view::Hit::AddProviderAction(action)) = hit_for_dialog {
                    match dialogs
                        .provider_jobs
                        .handle_add_action(dialog, action, dialogs.scope)
                    {
                        crate::add_provider::KeyOutcome::Stay => {}
                        crate::add_provider::KeyOutcome::Close => *dialogs.add_dialog = None,
                        crate::add_provider::KeyOutcome::OpenBrowser(url) => {
                            blora_runtime::open_url(&url)
                        }
                        crate::add_provider::KeyOutcome::Saved(saved) => {
                            *status = crate::accept_saved_provider(
                                saved,
                                dialogs.provider,
                                dialogs.model,
                                dialogs.provider_dialog,
                                dialogs.logged_in,
                                None,
                                None,
                                None,
                            );
                            *dialogs.add_dialog = None;
                            let provider = dialogs.provider.clone();
                            let model = dialogs.model.clone();
                            if !provider.trim().is_empty() && !model.trim().is_empty() {
                                let workspace_key =
                                    crate::slash_support::workspace_preference_key(workspace);
                                let _ = commit_daemon_routing(
                                    daemon,
                                    right,
                                    self.active.clone(),
                                    &workspace_key,
                                    provider,
                                    model,
                                    status,
                                );
                            }
                        }
                        crate::add_provider::KeyOutcome::ModelConnected(message) => {
                            *dialogs.add_dialog = None;
                            finish_model_connect(&mut dialogs, message, status);
                        }
                    }
                    return;
                }
                if crate::add_provider::dispatch_pointer(
                    hit_for_dialog.as_ref(),
                    crate::add_provider::PointerContext {
                        dialog: dialogs.add_dialog,
                        provider_override: dialogs.provider,
                        model_override: dialogs.model,
                        provider_dialog: dialogs.provider_dialog,
                        logged_in: dialogs.logged_in,
                        runtime: None,
                        session_id: None,
                        workspace: None,
                        status,
                    },
                ) {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Provider)
                && let Some(dialog) = dialogs.provider_dialog.as_mut()
            {
                let pick_target = dialogs
                    .settings_dialog
                    .as_ref()
                    .is_some_and(|settings| settings.picking_model_target().is_some());
                let display_preferences = dialogs.display_preferences;
                if let Some(code) = key_for_dialog {
                    match crate::provider_dialog::key_action(dialog, code) {
                        crate::provider_dialog::KeyAction::Stay => {}
                        crate::provider_dialog::KeyAction::Close => {
                            *dialogs.provider_dialog = None;
                            if let Some(settings) = dialogs.settings_dialog.as_mut() {
                                crate::settings::cancel_settings_model_pick(settings);
                            }
                        }
                        crate::provider_dialog::KeyAction::CancelConfirmation => {
                            *status = "已取消 CrewRouter 路由变更".to_owned();
                        }
                        crate::provider_dialog::KeyAction::LoadLibrary => {
                            dialogs.provider_jobs.ensure_library(dialog, dialogs.scope);
                        }
                        crate::provider_dialog::KeyAction::LoadModels { team, provider } => {
                            dialogs.provider_jobs.load_models(
                                dialog,
                                team,
                                provider,
                                dialogs.scope,
                            );
                        }
                        crate::provider_dialog::KeyAction::CommitModel => {
                            if pick_target {
                                if let Some((provider_id, model_id)) =
                                    crate::provider_dialog::selected_model(dialog)
                                {
                                    *dialogs.provider_dialog = None;
                                    if let Some(settings) = dialogs.settings_dialog.as_mut() {
                                        crate::settings::apply_picked_settings_model(
                                            settings,
                                            display_preferences,
                                            &provider_id,
                                            &model_id,
                                            status,
                                        );
                                    }
                                }
                                return;
                            }
                            if let Some(option) = dialog.current() {
                                let provider_id = option.id.clone();
                                let model_id = dialog
                                    .current_models()
                                    .get(dialog.model_selected)
                                    .map(|item| item.id.clone())
                                    .unwrap_or_default();
                                *dialogs.provider = provider_id.clone();
                                *dialogs.model = model_id.clone();
                                *dialogs.provider_dialog = None;
                                let workspace_key =
                                    crate::slash_support::workspace_preference_key(workspace);
                                let _ = commit_daemon_routing(
                                    daemon,
                                    right,
                                    self.active.clone(),
                                    &workspace_key,
                                    provider_id,
                                    model_id,
                                    status,
                                );
                            }
                        }
                        crate::provider_dialog::KeyAction::CommitCrewModel => {
                            let selected = dialog
                                .filtered_crew_models()
                                .nth(dialog.crew_model_selected)
                                .map(|model| model.model_id.clone());
                            let Some(model_id) = selected else {
                                *status = "没有可用的匹配模型".to_owned();
                                return;
                            };
                            if pick_target {
                                *dialogs.provider_dialog = None;
                                if let Some(settings) = dialogs.settings_dialog.as_mut() {
                                    crate::settings::apply_picked_settings_model(
                                        settings,
                                        display_preferences,
                                        "crewrouter",
                                        &model_id,
                                        status,
                                    );
                                }
                                return;
                            }
                            match crate::provider_dialog::prepare_crew_confirmation(model_id) {
                                Ok(confirmation) => {
                                    let key_name = confirmation.key_name.clone();
                                    dialog.confirmation = Some(confirmation);
                                    *status =
                                        format!("请确认 CrewRouter Key「{key_name}」路由队列变更");
                                }
                                Err(error) => {
                                    *status = format!("无法准备 CrewRouter 路由切换：{error}");
                                }
                            }
                        }
                        crate::provider_dialog::KeyAction::OpenCatalog => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::AddProvider);
                            *dialogs.add_dialog =
                                Some(dialogs.provider_jobs.open_catalog(dialogs.scope));
                        }
                        crate::provider_dialog::KeyAction::SetupCrew
                        | crate::provider_dialog::KeyAction::Connect => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Connect);
                            *dialogs.connect_dialog = Some(
                                crate::connect_wizard::open_connect_dialog(Some(&daemon.client)),
                            );
                        }
                        crate::provider_dialog::KeyAction::Login => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Onboarding);
                            *dialogs.onboarding = Some(crate::onboarding::Onboarding::new(true));
                        }
                        crate::provider_dialog::KeyAction::Confirm => {
                            if pick_target {
                                let picked = if dialog.is_crewrouter() {
                                    dialog.confirmation.take().map(|confirmation| {
                                        ("crewrouter".to_owned(), confirmation.model_id)
                                    })
                                } else {
                                    crate::provider_dialog::selected_model(dialog)
                                };
                                if let Some((provider_id, model_id)) = picked {
                                    *dialogs.provider_dialog = None;
                                    if let Some(settings) = dialogs.settings_dialog.as_mut() {
                                        crate::settings::apply_picked_settings_model(
                                            settings,
                                            display_preferences,
                                            &provider_id,
                                            &model_id,
                                            status,
                                        );
                                    }
                                }
                                return;
                            }
                            if dialog.is_crewrouter() {
                                if let Some(confirmation) = dialog.confirmation.take() {
                                    let model_id = confirmation.model_id;
                                    *dialogs.provider_dialog = None;
                                    let workspace_key =
                                        crate::slash_support::workspace_preference_key(workspace);
                                    if right.dialog_owner_is_main(dialogs.top_dialog) {
                                        *status = "正在更新 CrewRouter 模型路由…".to_owned();
                                    }
                                    let _ = dispatch_daemon_crew_route(
                                        daemon,
                                        right,
                                        self.active.clone(),
                                        &workspace_key,
                                        model_id,
                                        status,
                                    );
                                }
                            } else if let Some(option) = dialog.current() {
                                let provider_id = option.id.clone();
                                let model_id = dialog
                                    .current_models()
                                    .get(dialog.model_selected)
                                    .map(|item| item.id.clone())
                                    .unwrap_or_default();
                                *dialogs.provider = provider_id.clone();
                                *dialogs.model = model_id.clone();
                                *dialogs.provider_dialog = None;
                                let workspace_key =
                                    crate::slash_support::workspace_preference_key(workspace);
                                let _ = commit_daemon_routing(
                                    daemon,
                                    right,
                                    self.active.clone(),
                                    &workspace_key,
                                    provider_id,
                                    model_id,
                                    status,
                                );
                            }
                        }
                    }
                    return;
                }
                if let Some(hit) = hit_for_dialog.as_ref() {
                    match crate::provider_dialog::pointer_action(dialog, hit, true) {
                        Some(crate::provider_dialog::PointerAction::OpenCatalog) => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::AddProvider);
                            *dialogs.add_dialog =
                                Some(dialogs.provider_jobs.open_catalog(dialogs.scope));
                        }
                        Some(crate::provider_dialog::PointerAction::SetupCrew) => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Connect);
                            *dialogs.connect_dialog = Some(
                                crate::connect_wizard::open_connect_dialog(Some(&daemon.client)),
                            );
                        }
                        Some(crate::provider_dialog::PointerAction::Login) => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Onboarding);
                            *dialogs.onboarding = Some(crate::onboarding::Onboarding::new(true));
                        }
                        Some(crate::provider_dialog::PointerAction::LoadLibrary) => {
                            dialogs.provider_jobs.ensure_library(dialog, dialogs.scope);
                        }
                        Some(crate::provider_dialog::PointerAction::LoadModels {
                            team,
                            provider,
                        }) => {
                            dialogs.provider_jobs.load_models(
                                dialog,
                                team,
                                provider,
                                dialogs.scope,
                            );
                        }
                        Some(crate::provider_dialog::PointerAction::AwaitCrewConfirmation) => {
                            if pick_target {
                                if let Some((provider_id, model_id)) =
                                    crate::provider_dialog::selected_model(dialog)
                                {
                                    *dialogs.provider_dialog = None;
                                    if let Some(settings) = dialogs.settings_dialog.as_mut() {
                                        crate::settings::apply_picked_settings_model(
                                            settings,
                                            display_preferences,
                                            &provider_id,
                                            &model_id,
                                            status,
                                        );
                                    }
                                }
                            } else {
                                *status = "CrewRouter 模型已选中，请确认更新队列".to_owned();
                            }
                        }
                        Some(crate::provider_dialog::PointerAction::ConfirmCrew) => {
                            let Some(confirmation) = dialog.confirmation.take() else {
                                return;
                            };
                            let model_id = confirmation.model_id;
                            *dialogs.provider_dialog = None;
                            if pick_target {
                                if let Some(settings) = dialogs.settings_dialog.as_mut() {
                                    crate::settings::apply_picked_settings_model(
                                        settings,
                                        display_preferences,
                                        "crewrouter",
                                        &model_id,
                                        status,
                                    );
                                }
                                return;
                            }
                            let workspace_key =
                                crate::slash_support::workspace_preference_key(workspace);
                            if right.dialog_owner_is_main(dialogs.top_dialog) {
                                *status = "正在更新 CrewRouter 模型路由…".to_owned();
                            }
                            let _ = dispatch_daemon_crew_route(
                                daemon,
                                right,
                                self.active.clone(),
                                &workspace_key,
                                model_id,
                                status,
                            );
                        }
                        Some(crate::provider_dialog::PointerAction::CancelCrew) => {
                            dialog.confirmation = None;
                            *status = "已取消 CrewRouter 路由变更".to_owned();
                        }
                        Some(crate::provider_dialog::PointerAction::CommitModel) => {
                            if pick_target {
                                if let Some((provider_id, model_id)) =
                                    crate::provider_dialog::selected_model(dialog)
                                {
                                    *dialogs.provider_dialog = None;
                                    if let Some(settings) = dialogs.settings_dialog.as_mut() {
                                        crate::settings::apply_picked_settings_model(
                                            settings,
                                            display_preferences,
                                            &provider_id,
                                            &model_id,
                                            status,
                                        );
                                    }
                                }
                                return;
                            }
                            if let Some(option) = dialog.current() {
                                let provider_id = option.id.clone();
                                let model_id = dialog
                                    .current_models()
                                    .get(dialog.model_selected)
                                    .map(|item| item.id.clone())
                                    .unwrap_or_default();
                                *dialogs.provider = provider_id.clone();
                                *dialogs.model = model_id.clone();
                                *dialogs.provider_dialog = None;
                                let workspace_key =
                                    crate::slash_support::workspace_preference_key(workspace);
                                let _ = commit_daemon_routing(
                                    daemon,
                                    right,
                                    self.active.clone(),
                                    &workspace_key,
                                    provider_id,
                                    model_id,
                                    status,
                                );
                            }
                        }
                        Some(crate::provider_dialog::PointerAction::Stay) | None => {}
                    }
                    return;
                }
            }
            // Settings is a page, not a modal: sidebar session navigation and
            // the `[`/`]` session shortcuts must reach the normal handlers.
            let on_channels_settings_page = dialogs.settings_dialog.as_ref().is_some_and(|d| {
                (d.page == crate::settings::CHANNELS_SETTINGS_PAGE
                    || d.page == crate::settings::GROUP_SETTINGS_PAGE)
                    && !d.minimized
            });
            let settings_page_bypass = matches!(
                hit_for_dialog,
                Some(
                    Hit::SidebarSession(_)
                        | Hit::SidebarSettings
                        | Hit::SidebarToggle
                        | Hit::PrevSession
                        | Hit::NextSession
                        | Hit::ProjectPicker
                        | Hit::SessionPicker
                        | Hit::SessionSearch
                        | Hit::Mode
                        | Hit::Harness
                )
            ) || (!on_channels_settings_page
                && matches!(key_for_dialog, Some(KeyCode::Char('[' | ']'))));
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Settings)
                && dialogs.settings_dialog.is_some()
                && !settings_page_bypass
            {
                if on_channels_settings_page && let Some(dialog) = dialogs.settings_dialog.as_mut()
                {
                    let outcome = if let Some(text) = paste_for_dialog {
                        if crate::channels_wizard::handle_channels_paste(dialog, text) {
                            crate::channels_wizard::ChannelsInputOutcome::Consumed
                        } else {
                            crate::channels_wizard::ChannelsInputOutcome::PassThrough
                        }
                    } else if let Some(key) = key_event_for_dialog {
                        crate::channels_wizard::handle_channels_key(
                            dialog,
                            key,
                            Some(&daemon.client),
                            status,
                        )
                    } else if hit_for_dialog.is_some() {
                        crate::channels_wizard::handle_channels_pointer(
                            dialog,
                            hit_for_dialog.as_ref(),
                            Some(&daemon.client),
                            status,
                        )
                    } else {
                        crate::channels_wizard::ChannelsInputOutcome::PassThrough
                    };
                    match outcome {
                        crate::channels_wizard::ChannelsInputOutcome::CloseSettings => {
                            *dialogs.settings_dialog = None;
                            return;
                        }
                        crate::channels_wizard::ChannelsInputOutcome::Consumed => {
                            return;
                        }
                        crate::channels_wizard::ChannelsInputOutcome::PassThrough => {}
                    }
                }
                let main_owner = right.dialog_owner_is_main(dialogs.top_dialog);
                let previous_permission = *permission;
                let previous_side_permission = right.side_permission(*permission);
                let mut settings_permission = if main_owner {
                    *permission
                } else {
                    previous_side_permission.unwrap_or(*permission)
                };
                let mut values = crate::settings::Values {
                    reduce_motion: dialogs.reduce_motion,
                    message_roles: dialogs.message_roles,
                    permission: &mut settings_permission,
                    hide_tools: dialogs.hide_tools,
                    model: dialogs.model,
                    provider: dialogs.provider,
                };
                if let Some(code) = key_for_dialog
                    && let Some(action) = crate::settings::InputAction::key_for_dialog(
                        code,
                        dialogs.settings_dialog.as_ref(),
                    )
                {
                    let mut daemon_action = None;
                    let was_focus = crate::settings::focus_mode();
                    crate::settings::dispatch_input_with(
                        action,
                        dialogs.top_dialog,
                        dialogs.settings_dialog,
                        dialogs.dialog_stack,
                        dialogs.onboarding,
                        dialogs.display_preferences,
                        &mut values,
                        status,
                        &mut daemon_action,
                    );
                    open_new_session_model_picker(
                        dialogs.settings_dialog.as_ref(),
                        dialogs.provider_dialog,
                        dialogs.dialog_stack,
                        dialogs.provider_jobs,
                        dialogs.scope,
                        dialogs.logged_in,
                    );
                    let previous_effective = if main_owner {
                        previous_permission
                    } else {
                        previous_side_permission.unwrap_or(previous_permission)
                    };
                    if settings_permission != previous_effective {
                        self.apply_permission_result(
                            apply_daemon_permission_change(
                                Some(daemon),
                                self.active.as_ref(),
                                main_owner,
                                previous_permission,
                                previous_side_permission,
                                settings_permission,
                                permission,
                                right,
                                dialogs.confirmed_permission,
                                dialogs.display_preferences,
                                status,
                            ),
                            main_owner,
                        );
                    }
                    let now_focus = crate::settings::focus_mode();
                    if now_focus != was_focus {
                        sidebar.collapsed = now_focus;
                        right.set_collapsed(now_focus);
                    }
                    if let Some(action) = daemon_action {
                        self.apply_daemon_action(
                            daemon,
                            action,
                            dialogs.settings_dialog,
                            workspace,
                        );
                    }
                    return;
                }
                let mut daemon_action = None;
                let was_focus = crate::settings::focus_mode();
                if hit_for_dialog.is_some()
                    && crate::settings::dispatch_pointer_with(
                        hit_for_dialog.as_ref(),
                        dialogs.top_dialog,
                        dialogs.settings_dialog,
                        dialogs.dialog_stack,
                        dialogs.onboarding,
                        dialogs.display_preferences,
                        &mut values,
                        status,
                        &mut daemon_action,
                    )
                {
                    open_new_session_model_picker(
                        dialogs.settings_dialog.as_ref(),
                        dialogs.provider_dialog,
                        dialogs.dialog_stack,
                        dialogs.provider_jobs,
                        dialogs.scope,
                        dialogs.logged_in,
                    );
                    let previous_effective = if main_owner {
                        previous_permission
                    } else {
                        previous_side_permission.unwrap_or(previous_permission)
                    };
                    if settings_permission != previous_effective {
                        self.apply_permission_result(
                            apply_daemon_permission_change(
                                Some(daemon),
                                self.active.as_ref(),
                                main_owner,
                                previous_permission,
                                previous_side_permission,
                                settings_permission,
                                permission,
                                right,
                                dialogs.confirmed_permission,
                                dialogs.display_preferences,
                                status,
                            ),
                            main_owner,
                        );
                    }
                    let now_focus = crate::settings::focus_mode();
                    if now_focus != was_focus {
                        sidebar.collapsed = now_focus;
                        right.set_collapsed(now_focus);
                    }
                    if let Some(action) = daemon_action {
                        self.apply_daemon_action(
                            daemon,
                            action,
                            dialogs.settings_dialog,
                            workspace,
                        );
                    }
                    return;
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }

            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Permission)
                && dialogs.permission_dialog.is_some()
            {
                let main_owner = right.dialog_owner_is_main(dialogs.top_dialog);
                let input = match key_for_dialog {
                    Some(code) => crate::traffic_controls::PickerInput::Key(code),
                    None => crate::traffic_controls::PickerInput::Click(hit_for_dialog.as_ref()),
                };
                let current = if main_owner {
                    *permission
                } else {
                    right.side_permission(*permission).unwrap_or(*permission)
                };
                self.apply_permission_result(
                    apply_daemon_picker_permission(
                        daemon,
                        self.active.as_ref(),
                        main_owner,
                        input,
                        dialogs.permission_dialog,
                        current,
                        permission,
                        right,
                        dialogs.confirmed_permission,
                        dialogs.display_preferences,
                        status,
                    ),
                    main_owner,
                );
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Theme)
                && dialogs.theme_dialog.is_some()
            {
                if let Some(code) = key_for_dialog
                    && crate::theme_dialog::dispatch_key(
                        dialogs.top_dialog,
                        code,
                        dialogs.theme_dialog,
                        status,
                        dialogs.display_preferences,
                    )
                {
                    return;
                }
                if hit_for_dialog.is_some()
                    && crate::theme_dialog::dispatch_pointer(
                        dialogs.top_dialog,
                        hit_for_dialog.as_ref(),
                        true,
                        dialogs.theme_dialog,
                        status,
                        dialogs.display_preferences,
                    )
                {
                    return;
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Connect)
                && dialogs.connect_dialog.is_some()
            {
                // A minimized window only restores on Enter; Esc still closes
                // like other dialogs, other keys and paste are swallowed.
                if dialogs
                    .connect_dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.minimized)
                {
                    if let Some(key) = key_event_for_dialog {
                        if key.code == KeyCode::Enter {
                            if let Some(dialog) = dialogs.connect_dialog.as_mut() {
                                dialog.minimized = false;
                            }
                            return;
                        }
                        if key.code != KeyCode::Esc {
                            return;
                        }
                    }
                    if paste_for_dialog.is_some() {
                        return;
                    }
                }
                if let Some(key) = key_event_for_dialog {
                    if key.code == KeyCode::Char('v')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(text) = crate::read_clipboard_text() {
                            crate::connect_wizard::paste_text_slot(dialogs.connect_dialog, &text);
                        }
                        return;
                    }
                    if crate::connect_wizard::dispatch_key(
                        dialogs.top_dialog,
                        dialogs.connect_dialog,
                        key,
                        status,
                        Some(&daemon.client),
                    ) {
                        apply_connect_outcome(&mut dialogs);
                        return;
                    }
                }
                if let Some(text) = paste_for_dialog {
                    crate::connect_wizard::paste_text_slot(dialogs.connect_dialog, text);
                    return;
                }
                if let Some(hit) = hit_for_dialog.as_ref() {
                    match hit {
                        Hit::TrafficMinimize => {
                            if let Some(dialog) = dialogs.connect_dialog.as_mut() {
                                crate::traffic_controls::apply_window_action(
                                    crate::traffic_controls::WindowAction::Minimize,
                                    &mut dialog.minimized,
                                    &mut dialog.fullscreen,
                                );
                            }
                            return;
                        }
                        Hit::TrafficOpenBrowser => {
                            if let Some(dialog) = dialogs.connect_dialog.as_mut() {
                                crate::traffic_controls::apply_window_action(
                                    crate::traffic_controls::WindowAction::ToggleFullscreen,
                                    &mut dialog.minimized,
                                    &mut dialog.fullscreen,
                                );
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                if crate::connect_wizard::dispatch_pointer(
                    dialogs.top_dialog,
                    dialogs.connect_dialog,
                    hit_for_dialog.as_ref(),
                    status,
                    Some(&daemon.client),
                ) {
                    apply_connect_outcome(&mut dialogs);
                    return;
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Project)
                && dialogs.project_picker.is_some()
            {
                let mut close = false;
                let mut submit_row = None;
                if let Some(code) = key_for_dialog {
                    match code {
                        KeyCode::Esc => close = true,
                        KeyCode::Up | KeyCode::Down => {
                            if let Some(picker) = dialogs.project_picker.as_mut() {
                                crate::project_picker::move_project_selection(
                                    picker,
                                    sessions,
                                    code == KeyCode::Down,
                                );
                            }
                        }
                        KeyCode::Enter => {
                            submit_row = dialogs
                                .project_picker
                                .as_ref()
                                .map(|picker| picker.selected);
                        }
                        _ => {}
                    }
                } else if let Some(hit) = hit_for_dialog.as_ref() {
                    match hit {
                        Hit::TrafficMinimize => {
                            if let Some(picker) = dialogs.project_picker.as_mut() {
                                crate::traffic_controls::apply_window_action(
                                    crate::traffic_controls::WindowAction::Minimize,
                                    &mut picker.minimized,
                                    &mut picker.fullscreen,
                                );
                            }
                        }
                        Hit::TrafficOpenBrowser => {
                            if let Some(picker) = dialogs.project_picker.as_mut() {
                                crate::traffic_controls::apply_window_action(
                                    crate::traffic_controls::WindowAction::ToggleFullscreen,
                                    &mut picker.minimized,
                                    &mut picker.fullscreen,
                                );
                            }
                        }
                        Hit::ProjectPickerRow(row) => submit_row = Some(*row),
                        _ => {}
                    }
                }
                if close {
                    *dialogs.project_picker = None;
                }
                if let Some(row) = submit_row {
                    let action = if let Some(picker) = dialogs.project_picker.as_mut() {
                        if crate::project_picker::select_project_row(picker, row, sessions) {
                            Some(crate::project_picker::project_row_action(
                                picker.selected,
                                sessions,
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    match action {
                        Some(crate::project_picker::ProjectRowAction::OpenSession(target)) => {
                            *dialogs.project_picker = None;
                            if let Some(session) = sessions.get(target)
                                && self.active.as_ref() != Some(&session.id)
                                && let Err(error) =
                                    self.dispatch(daemon, Command::Select(session.id.clone()))
                            {
                                *status = error;
                            }
                        }
                        Some(crate::project_picker::ProjectRowAction::Create) => {
                            let fallback = self
                                .active
                                .as_ref()
                                .and_then(|active| {
                                    sessions.iter().find(|session| &session.id == active)
                                })
                                .map(|session| std::path::PathBuf::from(&session.workspace_path))
                                .unwrap_or_else(|| workspace.to_path_buf());
                            *dialogs.folder_picker =
                                Some(crate::project_picker::open_folder_picker(&fallback));
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Folder);
                        }
                        Some(crate::project_picker::ProjectRowAction::Ignore) | None => {}
                    }
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Folder)
                && dialogs.folder_picker.is_some()
            {
                let mut result = crate::project_picker::FolderResult::Ignore;
                let mut consumed = key_for_dialog.is_some() || hit_for_dialog.is_some();
                match &event {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        if key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        {
                            if key.code == KeyCode::Char('v')
                                && key.modifiers.contains(KeyModifiers::CONTROL)
                                && let Some(text) = crate::read_clipboard_text()
                                && let Some(picker) = dialogs.folder_picker.as_mut()
                            {
                                crate::project_picker::paste_into_folder_picker(picker, &text);
                            }
                        } else {
                            result = crate::project_picker::FolderInput::Key(key.code)
                                .apply(dialogs.folder_picker);
                        }
                    }
                    Event::Paste(text) => {
                        consumed = true;
                        if let Some(picker) = dialogs.folder_picker.as_mut() {
                            crate::project_picker::paste_into_folder_picker(picker, text);
                        }
                    }
                    _ => {
                        if let Some(hit) = hit_for_dialog.as_ref() {
                            match hit {
                                Hit::TrafficMinimize => {
                                    if let Some(picker) = dialogs.folder_picker.as_mut() {
                                        crate::traffic_controls::apply_window_action(
                                            crate::traffic_controls::WindowAction::Minimize,
                                            &mut picker.minimized,
                                            &mut picker.fullscreen,
                                        );
                                    }
                                }
                                Hit::TrafficOpenBrowser => {
                                    if let Some(picker) = dialogs.folder_picker.as_mut() {
                                        crate::traffic_controls::apply_window_action(
                                            crate::traffic_controls::WindowAction::ToggleFullscreen,
                                            &mut picker.minimized,
                                            &mut picker.fullscreen,
                                        );
                                    }
                                }
                                Hit::FolderPickerRow(row) => {
                                    let _ = crate::project_picker::FolderInput::Row(*row)
                                        .apply(dialogs.folder_picker);
                                }
                                Hit::FolderPickerPath => {
                                    if let Some(picker) = dialogs.folder_picker.as_mut()
                                        && !picker.editing_path
                                    {
                                        picker.begin_path_edit();
                                    }
                                }
                                Hit::FolderPickerOpen => {
                                    result = crate::project_picker::FolderInput::Open
                                        .apply(dialogs.folder_picker);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if let crate::project_picker::FolderResult::Open(path) = result {
                    match path.to_str() {
                        Some(path) => {
                            if let Err(error) = self.dispatch(
                                daemon,
                                Command::CreateAt {
                                    workspace: path.to_owned(),
                                    mode: crate::settings::apply_new_session_ui_defaults(
                                        dialogs.display_preferences,
                                        permission,
                                        &mut *dialogs.confirmed_permission,
                                        &mut *dialogs.provider,
                                        &mut *dialogs.model,
                                    ),
                                },
                            ) {
                                *status = error;
                            }
                        }
                        None => *status = "项目路径不是有效的 UTF-8".into(),
                    }
                }
                if consumed {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Harness)
                && dialogs.harness_dialog.is_some()
            {
                let mut close = false;
                let mut selected_kind = None;
                if let Some(dialog) = dialogs.harness_dialog.as_mut() {
                    match (key_for_dialog, hit_for_dialog.as_ref()) {
                        (Some(KeyCode::Esc), _) => close = true,
                        (Some(code), _) => selected_kind = dialog.key(code),
                        (_, Some(Hit::HarnessRow(row))) => selected_kind = dialog.select(*row),
                        (_, Some(Hit::TrafficMinimize)) => {
                            crate::traffic_controls::apply_window_action(
                                crate::traffic_controls::WindowAction::Minimize,
                                &mut dialog.minimized,
                                &mut dialog.fullscreen,
                            );
                        }
                        (_, Some(Hit::TrafficOpenBrowser)) => {
                            crate::traffic_controls::apply_window_action(
                                crate::traffic_controls::WindowAction::ToggleFullscreen,
                                &mut dialog.minimized,
                                &mut dialog.fullscreen,
                            );
                        }
                        _ => {}
                    }
                }
                if close {
                    *dialogs.harness_dialog = None;
                    if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                        return;
                    }
                } else if let Some(kind) = selected_kind {
                    *dialogs.harness_dialog = None;
                    if self.running {
                        *status = crate::i18n::tr(
                            "harness.running",
                            "前台运行中不能切换执行内核，请先取消或等待完成",
                        );
                    } else if let Some(id) = self.active.clone()
                        && let Err(error) = self.dispatch(daemon, Command::Harness(id, kind))
                    {
                        *status = error;
                    }
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
        }
        if !quit && !self.confirm_exit && question.is_none() && git_dialog.is_some() {
            let hit = match &event {
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                    hits.hit(mouse.column, mouse.row)
                }
                _ => None,
            };
            if let Some(request) =
                self.git
                    .event(git_dialog, &event, hit, right.daemon_editor_dirty(), status)
                && let Some(id) = self.active.clone()
                && let Err(error) = self.dispatch_git(daemon, id, request, git_dialog.as_mut())
            {
                *status = error;
            }
            return;
        }
        if !quit
            && question.is_none()
            && !self.confirm_exit
            && context.is_none()
            && picker.is_none()
            && menu.is_none()
        {
            use crate::right_panel::DaemonFileAction;
            if let Event::Mouse(mouse) = &event
                && mouse.kind == MouseEventKind::Down(MouseButton::Left)
            {
                right.blur_if_outside(mouse.column, mouse.row);
                if right.daemon_mouse_action(mouse.column, mouse.row, &daemon.client, workspace) {
                    return;
                }
            }
            let save_key = matches!(&event, Event::Key(key) if right.editor_focused() && key.kind == KeyEventKind::Press && key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL));
            let file_action = if save_key {
                Some(DaemonFileAction::Save)
            } else {
                right.daemon_file_action(&event)
            };
            if let Some(action) = file_action {
                let command = match action {
                    DaemonFileAction::Browse(path) => self
                        .active
                        .clone()
                        .zip(path.to_str())
                        .map(|(id, path)| Command::Browse(id, path.into())),
                    DaemonFileAction::Open(path) => self
                        .active
                        .clone()
                        .zip(path.to_str())
                        .map(|(id, path)| Command::Open(id, path.into())),
                    DaemonFileAction::OpenMedia(path) => self
                        .active
                        .clone()
                        .zip(path.to_str())
                        .map(|(id, path)| Command::OpenMedia(id, path.into())),
                    DaemonFileAction::Save => {
                        self.active.clone().zip(right.daemon_document()).and_then(
                            |(id, (path, contents))| {
                                let path = path.to_str()?;
                                Some(Command::Save(
                                    id,
                                    path.into(),
                                    contents.into(),
                                    self.revisions.get(path)?.clone(),
                                ))
                            },
                        )
                    }
                    DaemonFileAction::Hide => {
                        right.hide_daemon_editor();
                        sidebar.set_drawer(MobileDrawer::None);
                        *status = "已返回会话".into();
                        None
                    }
                    DaemonFileAction::Handled => None,
                };
                if let Some(command) = command
                    && let Err(error) = self.dispatch(daemon, command)
                {
                    *status = error;
                }
                return;
            }
            if right.editor_focused() && right.daemon_editor_event(&event) {
                if !right.editor_focused() {
                    sidebar.set_drawer(MobileDrawer::None);
                    *status = "已返回会话".into();
                }
                return;
            }
            let agents_route_consumes = right.agents_focused() && right.agents_capture_active();
            if !agents_route_consumes
                && !right.editor_focused()
                && !right.terminal_focused()
                && dialogs.top_dialog.is_none()
                && let Event::Key(key) = &event
                && key.kind == KeyEventKind::Press
                && key.code == KeyCode::BackTab
                && key.modifiers.contains(KeyModifiers::SHIFT)
            {
                if right.chat_focused() {
                    if let Some(current) = right.open_permission_control(*permission) {
                        *dialogs.permission_dialog =
                            Some(crate::view::PermissionDialog::new(current));
                        dialogs
                            .dialog_stack
                            .activate(crate::dialogs::DialogId::Permission);
                    }
                } else if !right.backtab_owned_by_panel() {
                    right.control_owner = crate::right_panel::ControlOwner::Main;
                    let previous = *permission;
                    let next = previous.cycle();
                    self.apply_permission_result(
                        apply_daemon_permission_change(
                            Some(daemon),
                            self.active.as_ref(),
                            true,
                            previous,
                            right.side_permission(previous),
                            next,
                            permission,
                            right,
                            dialogs.confirmed_permission,
                            dialogs.display_preferences,
                            status,
                        ),
                        true,
                    );
                }
                return;
            }
            if let Event::Mouse(mouse) = &event
                && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(control) = right.control_event(&event)
                && let Some(chat) = right.chat.as_ref()
            {
                right.control_owner = crate::right_panel::ControlOwner::Side(chat.id.clone());
                let current_permission = chat.permission(*permission);
                let route = chat
                    .route()
                    .map(|(model, provider)| (model.to_owned(), provider.to_owned()));
                match control {
                    crate::right_panel::Control::Provider => {
                        let (model, provider) = route.unwrap_or_else(|| {
                            (dialogs.model.to_string(), dialogs.provider.to_string())
                        });
                        let mut dialog = crate::provider_dialog::open_provider_dialog(
                            &provider,
                            &model,
                            dialogs.logged_in,
                        );
                        if dialog.is_crewrouter()
                            && dialog.current().is_some_and(|option| option.available)
                        {
                            dialogs
                                .provider_jobs
                                .ensure_library(&mut dialog, dialogs.scope);
                        }
                        *dialogs.provider_dialog = Some(dialog);
                        dialogs
                            .dialog_stack
                            .activate(crate::dialogs::DialogId::Provider);
                    }
                    crate::right_panel::Control::Permission => {
                        *dialogs.permission_dialog =
                            Some(crate::view::PermissionDialog::new(current_permission));
                        dialogs
                            .dialog_stack
                            .activate(crate::dialogs::DialogId::Permission);
                    }
                    crate::right_panel::Control::Context => {
                        *context = Some(crate::input_routing::open_context_dialog(&daemon.client));
                        dialogs
                            .dialog_stack
                            .activate(crate::dialogs::DialogId::Context);
                    }
                }
                return;
            }
            if right.daemon_panel_event_with_main_permission(
                &event,
                Some(&daemon.client),
                *permission,
            ) {
                return;
            }
        }
        if let Event::Mouse(mouse) = &event
            && matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            )
        {
            use crate::input_routing::{WheelAction, WheelDialogs, route_wheel};
            let action = route_wheel(
                dialogs.top_dialog,
                hits,
                *mouse,
                sidebar,
                WheelDialogs {
                    session: picker.as_mut(),
                    context: context.as_mut(),
                    mcp: dialogs.mcp_dialog.as_mut(),
                    harness: dialogs.harness_dialog.as_mut(),
                    permission: dialogs.permission_dialog.as_mut(),
                    git: git_dialog.as_mut(),
                    folder: dialogs.folder_picker.as_mut(),
                    question: question.as_mut(),
                    tool: dialogs.tool_dialog.as_mut(),
                    tool_detail: dialogs.tool_detail_dialog.as_mut(),
                    project: dialogs.project_picker.as_mut(),
                    project_rows: crate::project_picker::project_row_count(sessions),
                    settings: dialogs.settings_dialog.as_mut(),
                    theme: dialogs.theme_dialog.as_mut(),
                    provider: dialogs.provider_dialog.as_mut(),
                    add_provider: dialogs.add_dialog.as_mut(),
                    connect: dialogs.connect_dialog.as_mut(),
                    mode: menu.as_mut(),
                },
            );
            match action {
                WheelAction::Consumed => {}
                WheelAction::Slash { up } => {
                    let slash_hits = crate::slash::matches(input);
                    crate::slash::scroll_selection(slash_selected, up, slash_hits.len());
                }
                WheelAction::Transcript(crate::interaction_state::ScrollAction::Nudge(delta)) => {
                    *scroll = scroll.saturating_add_signed(delta);
                }
                WheelAction::Transcript(_) => {}
            }
            return;
        }
        let hit = match &event {
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                hits.hit(mouse.column, mouse.row)
            }
            _ => None,
        };
        let key = match &event {
            Event::Key(key) if key.kind == KeyEventKind::Press => Some(*key),
            _ => None,
        };
        if self.confirmation.is_some() && !quit {
            match key.map(|key| key.code) {
                Some(KeyCode::Char('y')) => {
                    if let Some(command) = self.confirmation.take()
                        && let Err(error) = self.dispatch(daemon, command)
                    {
                        *status = error;
                    }
                }
                Some(KeyCode::Char('n') | KeyCode::Esc) => {
                    self.confirmation = None;
                    *status = "已取消".into();
                }
                _ => {}
            }
            return;
        }
        if self.confirm_exit {
            let decision = if quit {
                Some("continue")
            } else if matches!(hit, Some(Hit::TrafficClose)) {
                self.confirm_exit = false;
                *status = "已留在会话".into();
                None
            } else if let Some(Hit::ExitConfirmRow(row)) = hit {
                match row {
                    0 => Some("stop"),
                    1 => Some("continue"),
                    _ => {
                        self.confirm_exit = false;
                        *status = "已留在会话".into();
                        None
                    }
                }
            } else {
                match key.map(|key| key.code) {
                    Some(KeyCode::Up) => {
                        self.confirm_exit_selected = self.confirm_exit_selected.saturating_sub(1);
                        None
                    }
                    Some(KeyCode::Down) => {
                        self.confirm_exit_selected = (self.confirm_exit_selected + 1).min(2);
                        None
                    }
                    Some(KeyCode::Enter) => match self.confirm_exit_selected {
                        0 => Some("stop"),
                        1 => Some("continue"),
                        _ => {
                            self.confirm_exit = false;
                            *status = "已留在会话".into();
                            None
                        }
                    },
                    Some(KeyCode::Char('1')) => Some("stop"),
                    Some(KeyCode::Char('2')) => Some("continue"),
                    Some(KeyCode::Char('3') | KeyCode::Esc) => {
                        self.confirm_exit = false;
                        *status = "已留在会话".into();
                        None
                    }
                    _ => None,
                }
            };
            if let Some(decision) = decision {
                self.confirm_exit = false;
                if right.daemon_editor_dirty() {
                    *status = "有未保存草稿；请保存或撤销修改后再离开".into();
                    return;
                }
                if let Err(error) = self.dispatch(daemon, Command::Exit(decision)) {
                    *status = error;
                }
            }
            return;
        }
        let mut slash_menu_submit = false;
        if let Some(Hit::Slash(index)) = &hit {
            let slash_hits = crate::slash::matches(input);
            crate::slash::select_pointer(slash_selected, *index, slash_hits.len());
            match crate::slash::pointer_action(&slash_hits, *index, self.active.is_some()) {
                crate::slash::PointerAction::Complete(command) => {
                    *input = crate::slash::complete(command);
                    *slash_selected = 0;
                    return;
                }
                crate::slash::PointerAction::Execute(command) => {
                    *input = command;
                    *slash_selected = 0;
                    slash_menu_submit = true;
                }
                crate::slash::PointerAction::Ignore => return,
            }
        }
        let id = self.active.clone();
        let code = key.map(|key| key.code);
        let open_picker = || {
            crate::session_picker::SessionPicker::new(
                sessions,
                id.as_ref(),
                coordinator.next_generation(),
            )
        };
        let cmd = if quit || matches!(hit, Some(Hit::Hint(HintAction::Quit))) {
            if self.running || self.switching {
                self.confirm_exit = true;
                self.confirm_exit_selected = 1;
                None
            } else {
                Some(Command::Exit("continue"))
            }
        } else if let (Some(form), Some(id)) = (question.as_mut(), id.as_ref()) {
            use crate::question::QuestionAction;
            let action = match hit {
                Some(Hit::TrafficClose) => QuestionAction::Dismiss,
                Some(Hit::TrafficMinimize) => {
                    crate::traffic_controls::apply_window_action(
                        crate::traffic_controls::WindowAction::Minimize,
                        &mut form.minimized,
                        &mut form.fullscreen,
                    );
                    QuestionAction::None
                }
                Some(Hit::TrafficOpenBrowser) => {
                    crate::traffic_controls::apply_window_action(
                        crate::traffic_controls::WindowAction::ToggleFullscreen,
                        &mut form.minimized,
                        &mut form.fullscreen,
                    );
                    QuestionAction::None
                }
                Some(Hit::QuestionOption(q, option)) if !form.minimized => {
                    form.click_option(q, option);
                    QuestionAction::None
                }
                Some(Hit::QuestionTab(tab)) if !form.minimized => {
                    form.click_tab(tab);
                    QuestionAction::None
                }
                Some(Hit::QuestionRow(row)) if !form.minimized => {
                    form.click_row(row, workspace);
                    QuestionAction::None
                }
                _ => match &event {
                    Event::Paste(text) => {
                        form.paste(text);
                        QuestionAction::None
                    }
                    _ => code.map_or(QuestionAction::None, |code| {
                        if form.minimized {
                            if code == KeyCode::Esc {
                                QuestionAction::Dismiss
                            } else {
                                QuestionAction::None
                            }
                        } else {
                            form.on_key(code, workspace)
                        }
                    }),
                },
            };
            match action {
                QuestionAction::None => None,
                QuestionAction::Dismiss => {
                    Some(Command::Answer(id.clone(), form.request_id.clone(), None))
                }
                QuestionAction::Submit(answer) => Some(Command::Answer(
                    id.clone(),
                    form.request_id.clone(),
                    Some(answer),
                )),
            }
        } else if let Some(dialog) = context.as_mut() {
            match (code, hit) {
                (Some(KeyCode::Esc), _) => *context = None,
                (_, Some(Hit::ContextTab(page))) => dialog.set_page(page),
                (_, Some(Hit::ContextRange(range))) => dialog.set_range(range),
                (Some(KeyCode::Left), _) => dialog.cycle_page(-1),
                (Some(KeyCode::Right), _) => dialog.cycle_page(1),
                (Some(KeyCode::Char('r')), _) => dialog.cycle_range(),
                (Some(KeyCode::Up), _) => dialog.scroll = dialog.scroll.saturating_sub(1),
                (Some(KeyCode::Down), _) => dialog.scroll = dialog.scroll.saturating_add(1),
                _ => {}
            }
            None
        } else if let Some(open) = picker.as_mut() {
            let chosen = match (code, hit) {
                (Some(KeyCode::Enter), _) => Some(open.selected),
                (_, Some(Hit::SessionPickerRow(row))) => Some(row),
                (Some(KeyCode::Esc), _) => {
                    *picker = None;
                    None
                }
                (Some(KeyCode::Up), _) => {
                    open.move_selection(false);
                    None
                }
                (Some(KeyCode::Down), _) => {
                    open.move_selection(true);
                    None
                }
                (Some(KeyCode::Backspace), _) => {
                    open.query.pop();
                    open.edit(sessions, coordinator.next_generation());
                    None
                }
                (Some(KeyCode::Char(ch)), _)
                    if key.is_some_and(|key| {
                        !key.modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    }) =>
                {
                    open.query.push(ch);
                    open.edit(sessions, coordinator.next_generation());
                    None
                }
                _ => None,
            };
            if let Some(row) = chosen {
                let selected = picker
                    .as_ref()
                    .and_then(|picker| picker.rows.get(row))
                    .map(|row| row.id.clone());
                *picker = None;
                if selected.is_some() {
                    *dialogs.settings_dialog = None;
                }
                selected.map(Command::Select)
            } else {
                None
            }
        } else if let Some(open) = menu.as_mut() {
            let mut close = false;
            let selected = match (code, hit) {
                (Some(KeyCode::Enter), _) => Some(open.selected),
                (_, Some(Hit::ModeRow(row))) => Some(row),
                (Some(KeyCode::Esc), _) | (_, Some(Hit::TrafficClose)) => {
                    close = true;
                    None
                }
                (_, Some(Hit::TrafficMinimize)) => {
                    crate::traffic_controls::apply_window_action(
                        crate::traffic_controls::WindowAction::Minimize,
                        &mut open.minimized,
                        &mut open.fullscreen,
                    );
                    None
                }
                (_, Some(Hit::TrafficOpenBrowser)) => {
                    crate::traffic_controls::apply_window_action(
                        crate::traffic_controls::WindowAction::ToggleFullscreen,
                        &mut open.minimized,
                        &mut open.fullscreen,
                    );
                    None
                }
                (Some(KeyCode::Up), _) => {
                    open.selected = open.selected.saturating_sub(1);
                    None
                }
                (Some(KeyCode::Down), _) => {
                    open.selected = (open.selected + 1).min(MODE_OPTIONS.len() - 1);
                    None
                }
                _ => None,
            };
            if close {
                *menu = None;
            }
            if let Some(row) = selected {
                *menu = None;
                id.clone()
                    .zip(MODE_OPTIONS.get(row))
                    .map(|(id, option)| Command::Mode(id, option.mode))
            } else {
                None
            }
        } else {
            if let Some(key_event) = key
                && dialogs.top_dialog.is_none()
            {
                let paste_key = (key_event.code == KeyCode::Char('v')
                    && key_event.modifiers.contains(KeyModifiers::CONTROL))
                    || key_event.code == KeyCode::Insert;
                if paste_key {
                    crate::clipboard::paste_clipboard_with_attachments(
                        input,
                        notice,
                        workspace,
                        id.as_ref().map(|sid| sid.as_str()),
                        &mut self.draft_attachments,
                    );
                    return;
                }
            }
            if let Event::Paste(text) = &event
                && dialogs.top_dialog.is_none()
            {
                crate::clipboard::insert_pasted_text_with_attachments(
                    input,
                    notice,
                    text,
                    workspace,
                    id.as_ref().map(|sid| sid.as_str()),
                    &mut self.draft_attachments,
                );
                return;
            }
            match (code, hit) {
                (_, Some(Hit::Allow | Hit::Hint(HintAction::Allow))) => id
                    .clone()
                    .zip(self.approvals.first())
                    .map(|(id, approval)| Command::Approval(id, approval.id.to_string(), true)),
                (_, Some(Hit::Deny | Hit::Hint(HintAction::Deny))) => id
                    .clone()
                    .zip(self.approvals.first())
                    .map(|(id, approval)| Command::Approval(id, approval.id.to_string(), false)),
                (_, Some(Hit::SidebarSession(row))) => {
                    *dialogs.settings_dialog = None;
                    sessions.get(row).map(|row| Command::Select(row.id.clone()))
                }
                (Some(KeyCode::Char('[' | ']')), _)
                    if input.is_empty()
                        && matches!(
                            dialogs.top_dialog,
                            None | Some(crate::dialogs::DialogId::Settings)
                        ) =>
                {
                    if sessions.is_empty() {
                        None
                    } else {
                        let forward = code == Some(KeyCode::Char(']'));
                        let current = id
                            .as_ref()
                            .and_then(|active| {
                                sessions.iter().position(|session| &session.id == active)
                            })
                            .unwrap_or(0);
                        let target = crate::session_lifecycle::move_visible_session_index(
                            sessions, current, forward,
                        );
                        let next = sessions
                            .get(target)
                            .map(|session| session.id.clone())
                            .filter(|next| Some(next) != id.as_ref());
                        if next.is_some() {
                            *dialogs.settings_dialog = None;
                        }
                        next.map(Command::Select)
                    }
                }
                (Some(KeyCode::Char('p')), _)
                    if key.is_some_and(|k| {
                        k.modifiers.contains(KeyModifiers::CONTROL) && input.is_empty()
                    }) =>
                {
                    crate::slash::open(input, slash_selected);
                    None
                }
                (Some(KeyCode::Char('n')), _)
                    if key.is_some_and(|k| k.modifiers.contains(KeyModifiers::CONTROL)) =>
                {
                    let current = id
                        .as_ref()
                        .and_then(|active| sessions.iter().find(|s| &s.id == active));
                    if crate::view::is_empty_session(projection, current) {
                        *status = "当前已是新对话".to_owned();
                        None
                    } else {
                        Some(Command::Create(
                            id.clone(),
                            crate::settings::apply_new_session_ui_defaults(
                                dialogs.display_preferences,
                                permission,
                                &mut *dialogs.confirmed_permission,
                                &mut *dialogs.provider,
                                &mut *dialogs.model,
                            ),
                        ))
                    }
                }
                (_, Some(Hit::ProjectPicker)) => {
                    dialogs
                        .dialog_stack
                        .activate(crate::dialogs::DialogId::Project);
                    *dialogs.project_picker = Some(crate::view::ProjectPicker {
                        selected: 0,
                        fullscreen: false,
                        minimized: false,
                    });
                    None
                }
                (_, Some(Hit::Harness)) => {
                    if self.running {
                        *status = crate::i18n::tr(
                            "harness.running",
                            "前台运行中不能切换执行内核，请先取消或等待完成",
                        );
                    } else {
                        let current = projection.map(|p| p.harness).unwrap_or_default();
                        dialogs
                            .dialog_stack
                            .activate(crate::dialogs::DialogId::Harness);
                        *dialogs.harness_dialog = Some(crate::view::HarnessDialog::new(current));
                    }
                    None
                }
                (
                    _,
                    Some(
                        hit @ (Hit::PrevSession
                        | Hit::NextSession
                        | Hit::Hint(HintAction::SessionNext)),
                    ),
                ) => {
                    if sessions.is_empty() {
                        None
                    } else {
                        let forward = !matches!(&hit, Hit::PrevSession);
                        let current = id
                            .as_ref()
                            .and_then(|active| {
                                sessions.iter().position(|session| &session.id == active)
                            })
                            .unwrap_or(0);
                        let target = crate::session_lifecycle::move_visible_session_index(
                            sessions, current, forward,
                        );
                        let next = sessions
                            .get(target)
                            .map(|session| session.id.clone())
                            .filter(|next| Some(next) != id.as_ref());
                        if next.is_some() {
                            *dialogs.settings_dialog = None;
                        }
                        next.map(Command::Select)
                    }
                }
                (_, Some(Hit::CancelRun)) => id
                    .clone()
                    .map(|id| Command::Query(id, "cancel".into(), String::new())),
                (_, Some(Hit::Notice)) => {
                    *notice = None;
                    None
                }
                (_, Some(Hit::Hint(HintAction::Close))) => {
                    *notice = None;
                    if crate::slash::is_open(input) {
                        input.clear();
                        *slash_selected = 0;
                    }
                    None
                }
                (_, Some(Hit::Hint(HintAction::Commands))) => {
                    if input.is_empty() {
                        input.push('/');
                        *slash_selected = 0;
                    }
                    None
                }
                (_, Some(Hit::Hint(HintAction::Complete))) => {
                    let hits = crate::slash::matches(input);
                    if let Some(command) = crate::slash::selected_command(&hits, *slash_selected) {
                        *input = crate::slash::complete(command);
                        *slash_selected = 0;
                    }
                    None
                }
                (Some(KeyCode::Char('k')), _)
                    if key.is_some_and(|k| k.modifiers.contains(KeyModifiers::CONTROL)) =>
                {
                    *picker = Some(open_picker());
                    None
                }
                (Some(KeyCode::Char('i')), _)
                    if key.is_some_and(|k| k.modifiers.contains(KeyModifiers::CONTROL)) =>
                {
                    let (w, h) = crossterm::terminal::size().unwrap_or((124, 24));
                    right.toggle_info_in(sidebar, w, h);
                    None
                }
                (_, Some(Hit::SessionPicker | Hit::SessionSearch)) => {
                    *picker = Some(open_picker());
                    None
                }
                (_, Some(Hit::MobileRightToggle)) => {
                    sidebar.set_drawer(MobileDrawer::Right);
                    None
                }
                (_, Some(Hit::GitStatus)) => id
                    .clone()
                    .map(|id| Command::GitPanel(id, git::Request::Open)),
                (_, Some(Hit::SidebarSettings)) => {
                    right.control_owner = crate::right_panel::ControlOwner::Main;
                    self.open_settings(daemon, &mut dialogs);
                    None
                }
                (_, Some(Hit::ToggleApprove)) => {
                    right.control_owner = crate::right_panel::ControlOwner::Main;
                    dialogs
                        .dialog_stack
                        .activate(crate::dialogs::DialogId::Permission);
                    let selected = right
                        .control_chat()
                        .map(|chat| chat.permission(*permission))
                        .unwrap_or(*permission);
                    *dialogs.permission_dialog = Some(crate::view::PermissionDialog::new(selected));
                    None
                }
                (_, Some(Hit::ProviderTarget)) => {
                    right.control_owner = crate::right_panel::ControlOwner::Main;
                    dialogs
                        .dialog_stack
                        .activate(crate::dialogs::DialogId::Provider);
                    let mut dialog = crate::provider_dialog::open_provider_dialog(
                        dialogs.provider,
                        dialogs.model,
                        dialogs.logged_in,
                    );
                    if dialog.is_crewrouter()
                        && dialog.current().is_some_and(|option| option.available)
                    {
                        dialogs
                            .provider_jobs
                            .ensure_library(&mut dialog, dialogs.scope);
                    }
                    *dialogs.provider_dialog = Some(dialog);
                    None
                }
                (_, Some(Hit::MobileLeftToggle)) => {
                    sidebar.set_drawer(MobileDrawer::Left);
                    None
                }
                (_, Some(Hit::MobileDrawerDismiss | Hit::MobileDrawerClose)) => {
                    sidebar.set_drawer(MobileDrawer::None);
                    None
                }
                (_, Some(Hit::Hint(HintAction::New))) => {
                    let current = id
                        .as_ref()
                        .and_then(|active| sessions.iter().find(|s| &s.id == active));
                    if crate::view::is_empty_session(projection, current) {
                        *status = "当前已是新对话".to_owned();
                        None
                    } else {
                        Some(Command::Create(
                            id.clone(),
                            crate::settings::apply_new_session_ui_defaults(
                                dialogs.display_preferences,
                                permission,
                                &mut *dialogs.confirmed_permission,
                                &mut *dialogs.provider,
                                &mut *dialogs.model,
                            ),
                        ))
                    }
                }
                (_, Some(Hit::ContextUsage)) => id.clone().map(Command::Usage),
                (_, Some(Hit::Mode)) => {
                    dialogs
                        .dialog_stack
                        .activate(crate::dialogs::DialogId::Mode);
                    *menu = Some(mode_menu(projection));
                    None
                }
                (Some(KeyCode::Char(ch @ ('y' | 'n'))), _)
                    if input.is_empty() && !self.approvals.is_empty() =>
                {
                    id.clone().map(|id| {
                        Command::Approval(id, self.approvals[0].id.to_string(), ch == 'y')
                    })
                }
                (Some(KeyCode::PageUp), _) => {
                    *scroll = scroll.saturating_add(10);
                    None
                }
                (Some(KeyCode::PageDown), _) => {
                    *scroll = scroll.saturating_sub(10);
                    None
                }
                (Some(KeyCode::Esc), _)
                    if self.running
                        && notice.is_none()
                        && sidebar.drawer() == MobileDrawer::None
                        && !input.starts_with('/') =>
                {
                    id.clone()
                        .map(|id| Command::Query(id, "cancel".into(), String::new()))
                }
                (Some(KeyCode::Esc), _) => {
                    *notice = None;
                    sidebar.set_drawer(MobileDrawer::None);
                    None
                }
                (Some(KeyCode::Enter), _) | (None, _)
                    if slash_menu_submit
                        || (code == Some(KeyCode::Enter) && input.starts_with('/')) =>
                {
                    let mut command = input.clone();
                    if crate::slash::is_open(&command) {
                        let hits = crate::slash::matches(&command);
                        match crate::slash::submit(input, &hits, &mut *slash_selected) {
                            crate::slash::SubmitAction::Execute(prepared) => command = prepared,
                            crate::slash::SubmitAction::ContinueAfterCompletion => return,
                            crate::slash::SubmitAction::Ignore => command.clear(),
                        }
                    } else {
                        input.clear();
                    }
                    let (raw_name, args) = crate::split_slash(&command);
                    let name = canonical_slash_name(raw_name);
                    let main_owner = right.dialog_owner_is_main(dialogs.top_dialog);
                    let previous_side_permission = right.side_permission(*permission);
                    let command_permission = if main_owner {
                        *permission
                    } else {
                        previous_side_permission.unwrap_or(*permission)
                    };
                    if let Some(plan) = crate::slash_commands::permission_command_plan(name, args) {
                        match plan {
                            crate::slash_commands::PermissionCommandPlan::Query => {
                                *notice = Some(crate::slash_commands::permission_summary(
                                    command_permission,
                                ));
                            }
                            crate::slash_commands::PermissionCommandPlan::Message(message) => {
                                *status = message;
                            }
                            crate::slash_commands::PermissionCommandPlan::Set(next) => {
                                self.apply_permission_result(
                                    apply_daemon_permission_change(
                                        Some(daemon),
                                        self.active.as_ref(),
                                        main_owner,
                                        *permission,
                                        previous_side_permission,
                                        next,
                                        permission,
                                        right,
                                        dialogs.confirmed_permission,
                                        dialogs.display_preferences,
                                        status,
                                    ),
                                    main_owner,
                                );
                            }
                        }
                        return;
                    }
                    match name {
                        "quit" | "exit" => {
                            if self.running {
                                self.confirm_exit = true;
                                self.confirm_exit_selected = 1;
                                None
                            } else {
                                Some(Command::Exit("continue"))
                            }
                        }
                        "settings" if args.is_empty() => {
                            right.control_owner = crate::right_panel::ControlOwner::Main;
                            self.open_settings(daemon, &mut dialogs);
                            None
                        }
                        "update" => {
                            right.control_owner = crate::right_panel::ControlOwner::Main;
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Settings);
                            let mut dialog = crate::view::SettingsDialog::with_daemon(
                                crate::update_settings::PAGE,
                                daemon.client.endpoint(),
                            );
                            dialog.update_page.busy = false;
                            dialog.update_page.refreshed_once = true;
                            *dialogs.settings_dialog = Some(dialog);
                            let _ = self.dispatch(daemon, Command::UpdateRefresh);
                            *status = "正在读取版本与自动更新状态…".to_owned();
                            None
                        }
                        "settings" => {
                            let previous_permission = *permission;
                            let main_owner = right.dialog_owner_is_main(dialogs.top_dialog);
                            let previous_side_permission = right.side_permission(*permission);
                            let mut settings_permission = if main_owner {
                                *permission
                            } else {
                                previous_side_permission.unwrap_or(*permission)
                            };
                            let previous_effective = settings_permission;
                            let outcome = crate::settings::apply_settings(
                                dialogs.display_preferences,
                                dialogs.reduce_motion,
                                dialogs.message_roles,
                                args,
                                &mut settings_permission,
                                dialogs.hide_tools,
                                dialogs.model,
                                dialogs.provider,
                            );
                            if settings_permission != previous_effective {
                                self.apply_permission_result(
                                    apply_daemon_permission_change(
                                        Some(daemon),
                                        self.active.as_ref(),
                                        main_owner,
                                        previous_permission,
                                        previous_side_permission,
                                        settings_permission,
                                        permission,
                                        right,
                                        dialogs.confirmed_permission,
                                        dialogs.display_preferences,
                                        status,
                                    ),
                                    main_owner,
                                );
                                return;
                            }
                            match outcome {
                                crate::SlashOutcome::Status(msg) => {
                                    *status = msg;
                                }
                                crate::SlashOutcome::Panel { body, .. } => *notice = Some(body),
                                _ => {}
                            }
                            let provider = dialogs.provider.trim().to_owned();
                            let model = dialogs.model.trim().to_owned();
                            if provider.is_empty() || model.is_empty() {
                                None
                            } else {
                                let workspace_key =
                                    crate::slash_support::workspace_preference_key(workspace);
                                let _ = commit_daemon_routing(
                                    daemon,
                                    right,
                                    self.active.clone(),
                                    &workspace_key,
                                    provider,
                                    model,
                                    status,
                                );
                                None
                            }
                        }
                        "theme" => {
                            if args.is_empty() {
                                dialogs
                                    .dialog_stack
                                    .activate(crate::dialogs::DialogId::Theme);
                                *dialogs.theme_dialog = Some(crate::open_theme_dialog());
                            } else {
                                match crate::theme::ThemePref::parse(args) {
                                    Some(pref) => {
                                        *status = crate::apply_theme_pref(
                                            pref,
                                            dialogs.display_preferences,
                                        )
                                    }
                                    None => {
                                        *status = "用法：/theme [coral|indigo|graphite|mono|circuit|dusk|dark|light|auto]".into();
                                    }
                                }
                            }
                            None
                        }
                        "connect" => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Connect);
                            *dialogs.connect_dialog = Some(
                                crate::connect_wizard::open_connect_dialog(Some(&daemon.client)),
                            );
                            None
                        }
                        "channels" => {
                            right.control_owner = crate::right_panel::ControlOwner::Main;
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Settings);
                            let mut dialog = crate::view::SettingsDialog::with_daemon(
                                crate::settings::CHANNELS_SETTINGS_PAGE,
                                daemon.client.endpoint(),
                            );
                            crate::channels_wizard::init_channels_panel(
                                &mut dialog.channels,
                                Some(&daemon.client),
                            );
                            *dialogs.settings_dialog = Some(dialog);
                            None
                        }
                        "status" | "info" | "session-info" => {
                            if let Some(session) = projection.and_then(|p| p.session.as_ref()) {
                                *status = format!(
                                    "permission={permission} · {}  {}  {}",
                                    session.id,
                                    session.mode.as_str(),
                                    session.status.as_str()
                                );
                            } else {
                                *status = format!("permission={permission}");
                            }
                            None
                        }
                        "tools" => {
                            let next = !*dialogs.hide_tools;
                            let saved = crate::appearance_prefs::save_kv(
                                dialogs.display_preferences,
                                "hide_tools",
                                if next { "true" } else { "false" },
                            );
                            match saved {
                                Ok(()) => {
                                    *dialogs.hide_tools = next;
                                    *status = if next {
                                        "已隐藏工具调用".into()
                                    } else {
                                        "已显示工具调用".into()
                                    };
                                }
                                Err(error) => *status = format!("保存工具显示设置失败：{error}"),
                            }
                            None
                        }
                        "reasoning" => {
                            let shown = crate::view::toggle_reasoning();
                            *status = if shown {
                                "已展开思考过程".into()
                            } else {
                                "已折叠思考过程".into()
                            };
                            None
                        }
                        "clear" => {
                            *notice = None;
                            *dialogs.search = None;
                            *status = "已清除面板与搜索".into();
                            None
                        }
                        "help" => {
                            *notice = Some(crate::slash::help_text(args));
                            None
                        }
                        "keymap" => {
                            *notice = Some(crate::slash::keymap_text());
                            None
                        }
                        "onboarding" => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Onboarding);
                            *dialogs.onboarding = Some(crate::onboarding::Onboarding::new(false));
                            None
                        }
                        "model" | "provider" => {
                            if args.is_empty() {
                                dialogs
                                    .dialog_stack
                                    .activate(crate::dialogs::DialogId::Provider);
                                let mut dialog = crate::provider_dialog::open_provider_dialog(
                                    dialogs.provider,
                                    dialogs.model,
                                    dialogs.logged_in,
                                );
                                if dialog.is_crewrouter()
                                    && dialog.current().is_some_and(|option| option.available)
                                {
                                    dialogs
                                        .provider_jobs
                                        .ensure_library(&mut dialog, dialogs.scope);
                                }
                                *dialogs.provider_dialog = Some(dialog);
                                None
                            } else {
                                if name == "model" {
                                    *dialogs.model = args.to_owned();
                                    *status = format!("模型已设为 {args}");
                                } else {
                                    *dialogs.provider = args.to_owned();
                                    *status = format!("供应商已设为 {args}");
                                }
                                let provider = dialogs.provider.trim().to_owned();
                                let model = dialogs.model.trim().to_owned();
                                if provider.is_empty() || model.is_empty() {
                                    None
                                } else {
                                    let workspace_key =
                                        crate::slash_support::workspace_preference_key(workspace);
                                    let _ = commit_daemon_routing(
                                        daemon,
                                        right,
                                        self.active.clone(),
                                        &workspace_key,
                                        provider,
                                        model,
                                        status,
                                    );
                                    None
                                }
                            }
                        }
                        "sessions" | "session" | "find" => {
                            let mut open = open_picker();
                            open.query = args.to_owned();
                            open.edit(sessions, coordinator.next_generation());
                            *picker = Some(open);
                            None
                        }
                        "search" => {
                            if args.is_empty() {
                                *dialogs.search = None;
                                *status = "已清除搜索".into();
                            } else {
                                *dialogs.search = Some(args.to_owned());
                                *status = format!("搜索：{args}");
                            }
                            None
                        }
                        "new" => Some(Command::Create(
                            id.clone(),
                            crate::settings::apply_new_session_ui_defaults(
                                dialogs.display_preferences,
                                permission,
                                &mut *dialogs.confirmed_permission,
                                &mut *dialogs.provider,
                                &mut *dialogs.model,
                            ),
                        )),
                        "context" => id.clone().map(Command::Usage),
                        "git" if args.is_empty() => id
                            .clone()
                            .map(|id| Command::GitPanel(id, git::Request::Open)),
                        "git" if matches!(args, "push" | "pull") => {
                            let direction = if args == "push" { "push" } else { "pull" };
                            self.confirmation =
                                id.clone().map(|id| Command::GitSync(id, direction));
                            *status =
                                format!("确认对当前会话工作区执行 Git {direction}？y 确认，n 取消");
                            None
                        }
                        "git" if args.starts_with("commit ") => {
                            if let Some((message, paths)) = args[7..].split_once(" -- ") {
                                let files = paths
                                    .split(',')
                                    .map(str::trim)
                                    .filter(|path| !path.is_empty())
                                    .map(str::to_owned)
                                    .collect::<Vec<_>>();
                                if !message.trim().is_empty()
                                    && !files.is_empty()
                                    && !right.daemon_editor_dirty()
                                {
                                    *notice =
                                        Some(format!("提交说明：{message}\n{}", files.join("\n")));
                                    *status = "确认提交列出的文件？y 确认，n 取消".into();
                                    self.confirmation = id
                                        .clone()
                                        .map(|id| Command::GitCommit(id, message.into(), files));
                                } else {
                                    *status = "请填写说明和要提交的文件，并先保存草稿".into();
                                }
                            } else {
                                *status = "用法：/git commit <说明> -- <文件1,文件2>".into();
                            }
                            None
                        }
                        "agents" | "subagents" => {
                            match args {
                                "" | "all" | "active" | "running" => {
                                    right.open_agents(args == "all")
                                }
                                _ => *status = "用法：/agents [all]".into(),
                            }
                            None
                        }
                        "files" => id.clone().map(|id| Command::Browse(id, args.into())),
                        "edit" if !args.is_empty() => {
                            id.clone().map(|id| Command::Open(id, args.into()))
                        }
                        "mode" => {
                            *menu = Some(mode_menu(projection));
                            None
                        }
                        "harness" if args.is_empty() => {
                            let current = projection.map(|p| p.harness).unwrap_or_default();
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Harness);
                            *dialogs.harness_dialog =
                                Some(crate::view::HarnessDialog::new(current));
                            None
                        }
                        "mcp" => match args {
                            "" | "refresh" => {
                                if let Some(id) = id.clone() {
                                    *status = crate::i18n::tr("mcp.title", "MCP 管理器");
                                    dialogs.dialog_stack.activate(crate::dialogs::DialogId::Mcp);
                                    let dialog = dialogs
                                        .mcp_dialog
                                        .get_or_insert_with(crate::view::McpDialog::new);
                                    dialog.refresh_requested = false;
                                    dialog.begin_refresh();
                                    Some(Command::McpStatus(id))
                                } else {
                                    *status = "当前没有活动会话".into();
                                    None
                                }
                            }
                            _ => {
                                *status = "usage: /mcp [refresh]".into();
                                None
                            }
                        },
                        "harness" => match blora_types::HarnessKind::all()
                            .into_iter()
                            .find(|harness| harness.as_str() == args)
                        {
                            Some(harness) => id.clone().map(|id| Command::Harness(id, harness)),
                            None => {
                                *status = "用法：/harness <内核>".into();
                                None
                            }
                        },
                        "recovery" if args == "confirm" => {
                            if let Some((id, request)) = self.recovery_review.clone() {
                                Some(Command::Acknowledge(id, request))
                            } else {
                                *status = "请先用 /recovery 打开核对清单".into();
                                None
                            }
                        }
                        "recovery" => id.clone().map(Command::Review),
                        _ => id
                            .clone()
                            .map(|id| Command::Query(id, raw_name.to_owned(), args.to_owned())),
                    }
                }
                (Some(KeyCode::Enter), _)
                | (_, Some(Hit::Hint(HintAction::Send | HintAction::Run)))
                    if !input.trim().is_empty() =>
                {
                    if self.recovery_blocked {
                        *status = "中断会话必须先用 /recovery 核对历史与外部副作用".into();
                        None
                    } else {
                        id.clone().map(|id| {
                            Command::Submit(
                                key.is_some_and(|key| key.modifiers.contains(KeyModifiers::ALT)),
                                id,
                                input.clone(),
                                *permission,
                                daemon_submit_confirmed(*permission, *dialogs.confirmed_permission),
                                dialogs.provider.clone(),
                                dialogs.model.clone(),
                                self.draft_attachments.attachments_for_text(input),
                            )
                        })
                    }
                }
                (Some(KeyCode::Backspace), _) => {
                    input.pop();
                    None
                }
                (Some(KeyCode::Char(ch)), _)
                    if key.is_some_and(|key| {
                        !key.modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    }) =>
                {
                    input.push(ch);
                    None
                }
                _ => {
                    if let Event::Paste(text) = &event
                        && dialogs.top_dialog.is_none()
                    {
                        input.push_str(text);
                    }
                    None
                }
            }
        };
        if let Some(command) = cmd {
            if right.daemon_editor_dirty()
                && matches!(
                    command,
                    Command::Select(_)
                        | Command::Create(..)
                        | Command::CreateAt { .. }
                        | Command::Exit(_)
                        | Command::Query(_, _, _)
                )
            {
                *status = "有未保存草稿；请保存或撤销修改后再离开".into();
                return;
            }
            let command = match command {
                Command::GitPanel(id, request) => {
                    if let Err(error) = self.dispatch_git(daemon, id, request, git_dialog.as_mut())
                    {
                        *status = error;
                    }
                    return;
                }
                other => other,
            };
            let submitting = matches!(command, Command::Submit(..));
            match self.dispatch(daemon, command) {
                Ok(()) if submitting => {
                    input.clear();
                    self.draft_attachments.clear();
                    *scroll = 0;
                    *notice = None;
                }
                Ok(()) => {}
                Err(error) => *status = error,
            }
        }
    }
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn canonical_slash_name(raw: &str) -> &str {
    crate::slash::resolve(raw).map_or(raw, |spec| spec.name)
}

fn restart_daemon(client: &DaemonClient, workspace: &std::path::Path) -> Result<(), String> {
    let home = client
        .home()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| "无法确定 daemon 数据目录".to_owned())?;
    client.stop_daemon(false).map_err(text)?;
    let discovery = home.join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(35);
    while discovery.exists() {
        if Instant::now() >= deadline {
            return Err("daemon 未能在 35 秒内停止".to_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // The process removes discovery before releasing the home lock.
    std::thread::sleep(Duration::from_millis(200));
    let bind = blora_types::daemon_network::resolve_tui_bind(&home)
        .map_err(text)?
        .to_string();
    let executable = std::env::current_exe().map_err(text)?;
    let mut last_error = String::new();
    for _ in 0..3 {
        let output = std::process::Command::new(&executable)
            .arg("--home")
            .arg(&home)
            .arg("--workspace")
            .arg(workspace)
            .arg("daemon")
            .arg("start")
            .arg("--background")
            .arg("--bind")
            .arg(&bind)
            .output()
            .map_err(text)?;
        if output.status.success() {
            return Ok(());
        }
        last_error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(if last_error.is_empty() {
        "重启 daemon 失败".to_owned()
    } else {
        format!("重启 daemon 失败：{last_error}")
    })
}

#[cfg(test)]
mod tool_event_tests {
    use super::*;
    use crate::dialogs::{DialogId, DialogStack};
    use crate::view::{Hit, HitMap, ToolDetailDialog, ToolDialog};
    use blora_session::TranscriptItem;
    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::layout::Rect;

    fn projection_with_tool() -> SessionProjection {
        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::Tool {
            name: "read_file".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: Some("{\"path\":\"a.txt\"}".to_owned()),
            output: Some("hello".to_owned()),
            call_id: None,
            attachments: Vec::new(),
        });
        projection
    }

    fn summary_hits() -> HitMap {
        let mut hits = HitMap::default();
        hits.tool_summary_rows = vec![(Rect::new(0, 0, 40, 1), vec![0])];
        hits
    }

    fn left_down(column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn esc() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
    }

    fn targets<'a>(
        stack: &'a mut DialogStack,
        dialog: &'a mut Option<ToolDialog>,
        detail: &'a mut Option<ToolDetailDialog>,
    ) -> ToolDialogTargets<'a> {
        ToolDialogTargets {
            stack,
            dialog,
            detail,
        }
    }

    #[test]
    fn single_summary_click_opens_the_daemon_tool_dialog() {
        let projection = projection_with_tool();
        let hits = summary_hits();
        let mut stack = DialogStack::default();
        let mut dialog = None;
        let mut detail = None;
        assert!(route_tool_event(
            &left_down(3, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert_eq!(stack.top(), Some(DialogId::Tool));
        assert_eq!(dialog.as_ref().map(|dialog| dialog.tools.len()), Some(1));
        assert!(detail.is_none());
    }

    #[test]
    fn tool_dialog_window_controls_minimize_and_restore_on_enter() {
        let projection = projection_with_tool();
        let mut hits = summary_hits();
        let mut stack = DialogStack::default();
        let mut dialog = None;
        let mut detail = None;
        assert!(route_tool_event(
            &left_down(3, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));

        hits.traffic_lights = [None, Some(Rect::new(5, 0, 1, 1)), None];
        assert!(route_tool_event(
            &left_down(5, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(dialog.as_ref().unwrap().minimized);

        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(route_tool_event(
            &enter,
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(!dialog.as_ref().unwrap().minimized);
        assert!(detail.is_none());

        hits.traffic_lights = [None, None, Some(Rect::new(7, 0, 1, 1))];
        assert!(route_tool_event(
            &left_down(7, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(dialog.as_ref().unwrap().fullscreen);
    }

    #[test]
    fn tool_dialog_row_click_opens_detail_and_escape_closes_both() {
        let projection = projection_with_tool();
        let mut hits = summary_hits();
        let mut stack = DialogStack::default();
        let mut dialog = None;
        let mut detail = None;
        assert!(route_tool_event(
            &left_down(3, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));

        hits.tool_detail_rows = vec![(Rect::new(0, 0, 40, 1), 0)];
        assert!(route_tool_event(
            &left_down(3, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert_eq!(stack.top(), Some(DialogId::ToolDetail));
        assert_eq!(
            detail
                .as_ref()
                .and_then(|dialog| dialog.tool())
                .map(|tool| tool.name.as_str()),
            Some("read_file")
        );

        assert!(route_tool_event(
            &esc(),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(detail.is_none());
        stack.sync(&[DialogId::Tool]);
        assert!(route_tool_event(
            &esc(),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(dialog.is_none());
    }

    #[test]
    fn another_modal_blocks_summary_clicks() {
        let projection = projection_with_tool();
        let hits = summary_hits();
        let mut stack = DialogStack::default();
        stack.activate(DialogId::Settings);
        let mut dialog = None;
        let mut detail = None;
        assert!(!route_tool_event(
            &left_down(3, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(dialog.is_none());
    }

    #[test]
    fn an_open_tool_dialog_consumes_keys_and_clicks_outside_its_rows() {
        let projection = projection_with_tool();
        let hits = summary_hits();
        let mut stack = DialogStack::default();
        stack.activate(DialogId::Tool);
        let mut dialog = Some(ToolDialog::new(vec![]));
        let mut detail = None;
        assert!(route_tool_event(
            &Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(route_tool_event(
            &left_down(90, 20),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert!(dialog.is_some());
    }

    #[test]
    fn side_summary_click_without_its_projection_opens_an_empty_dialog() {
        let projection = projection_with_tool();
        let mut hits = HitMap::default();
        hits.side_tool_summary_rows =
            vec![(Rect::new(0, 0, 40, 1), SessionId::generate(), vec![0])];
        let mut stack = DialogStack::default();
        let mut dialog = None;
        let mut detail = None;
        assert!(route_tool_event(
            &left_down(3, 0),
            &hits,
            Some(&projection),
            None,
            targets(&mut stack, &mut dialog, &mut detail),
        ));
        assert_eq!(dialog.as_ref().map(|dialog| dialog.tools.len()), Some(0));
        assert!(matches!(dialog, Some(_)));
    }

    #[test]
    fn summary_hit_is_not_a_tool_detail_row() {
        let hits = summary_hits();
        assert_eq!(hits.hit(3, 0), Some(Hit::ToolSummary(vec![0])));
    }

    #[test]
    fn daemon_submit_only_confirms_yolo_when_the_selected_mode_is_yolo() {
        use blora_policy::PermissionMode::{Auto, Yolo};
        assert!(!daemon_submit_confirmed(Auto, Yolo));
        assert!(!daemon_submit_confirmed(Yolo, Auto));
        assert!(daemon_submit_confirmed(Yolo, Yolo));
    }

    #[test]
    fn startup_warnings_merge_once_and_interrupted_is_preserved() {
        let mut warning = Some("⚠ 全自动".to_owned());
        let mut passport = Some("CrewRouter login expired".to_owned());
        assert_eq!(
            take_startup_status(&mut warning, &mut passport, false).as_deref(),
            Some("⚠ 全自动\nCrewRouter login expired")
        );
        assert_eq!(
            take_startup_status(&mut warning, &mut passport, false),
            None
        );

        let mut warning = Some("读取偏好失败".to_owned());
        let mut passport = None;
        let status = take_startup_status(&mut warning, &mut passport, true).unwrap();
        assert!(status.contains("读取偏好失败"));
        assert!(status.contains("中断结果未知"));
        assert_eq!(warning, None);

        let mut warning = None;
        let mut passport = None;
        assert_eq!(
            take_startup_status(&mut warning, &mut passport, true).as_deref(),
            Some("中断结果未知；请使用 /recovery 核对历史与外部副作用")
        );
        assert_eq!(
            take_startup_status(&mut warning, &mut passport, false),
            None
        );
    }

    #[test]
    fn permission_startup_warning_clears_only_after_a_successful_main_change() {
        let mut ui = Ui::default();
        ui.set_permission_startup_warning("读取权限偏好失败".to_owned());
        ui.apply_permission_result(false, true);
        assert!(ui.pending_permission_warning.is_some());
        ui.apply_permission_result(true, false);
        assert!(ui.pending_permission_warning.is_some());
        ui.apply_permission_result(true, true);
        assert!(ui.pending_permission_warning.is_none());
    }

    #[test]
    fn daemon_permission_change_distinguishes_main_success_and_side_or_failed_changes() {
        use blora_policy::PermissionMode::{Ask, Auto, Plan, Yolo};
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut paths = Vec::new();
            for index in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 2048];
                loop {
                    let size = stream.read(&mut chunk).unwrap();
                    if size == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..size]);
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let len = headers
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if request.len() >= end + len {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&request);
                paths.push(request.lines().next().unwrap_or("").to_owned());
                let body = if index == 0 {
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#
                } else {
                    "{}"
                };
                write!(
                    stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
                )
                .unwrap();
            }
            paths
        });
        let client = crate::daemon_client::DaemonClient::connect(endpoint).unwrap();
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut panel = crate::right_panel::RightPanel::default();
        panel.open(
            crate::right_panel::Tab::Chat,
            &runtime,
            std::path::Path::new("/tmp"),
        );
        let side_id = panel.chat.as_ref().unwrap().id.clone();
        panel.control_owner = crate::right_panel::ControlOwner::Side(side_id.clone());
        let mut permission = Ask;
        let mut confirmed = Ask;
        let mut status = String::new();
        let session = SessionId::generate();

        let inbox = WorkerInbox::new();
        let pump = crate::event_pump::EventPump::new();
        let (tx, rx) = mpsc::channel();
        let daemon = MainDaemon {
            client: client.clone(),
            commands: CommandSender(Arc::clone(&inbox)),
            replies: rx,
            reply_tx: tx,
            wake: pump.wake_sender(),
        };

        assert!(apply_daemon_permission_change(
            Some(&daemon),
            Some(&session),
            true,
            Ask,
            None,
            Plan,
            &mut permission,
            &mut panel,
            &mut confirmed,
            &runtime,
            &mut status,
        ));
        assert_eq!(permission, Plan);
        assert!(matches!(
            daemon.replies.recv_timeout(Duration::from_secs(3)).unwrap(),
            Reply::AsyncJob {
                tag: "permission_ok",
                ..
            }
        ));

        assert!(!apply_daemon_permission_change(
            Some(&daemon),
            Some(&session),
            false,
            Plan,
            Some(Plan),
            Yolo,
            &mut permission,
            &mut panel,
            &mut confirmed,
            &runtime,
            &mut status,
        ));
        assert_eq!(permission, Plan);
        assert_eq!(panel.control_chat().unwrap().permission(Plan), Yolo);
        assert!(matches!(
            daemon.replies.recv_timeout(Duration::from_secs(3)).unwrap(),
            Reply::AsyncJob {
                tag: "permission_ok",
                ..
            }
        ));
        assert!(!apply_daemon_permission_change(
            None,
            Some(&session),
            true,
            Plan,
            None,
            Auto,
            &mut permission,
            &mut panel,
            &mut confirmed,
            &runtime,
            &mut status,
        ));
        assert_eq!(permission, Plan);

        let paths = server.join().unwrap();
        assert!(
            paths
                .iter()
                .any(|path| path.contains(&format!("/api/sessions/{session}/permission")))
        );
        assert!(
            paths
                .iter()
                .any(|path| path.contains(&format!("/api/sessions/{side_id}/permission")))
        );
    }

    #[test]
    fn daemon_slash_aliases_resolve_to_canonical_names() {
        assert_eq!(canonical_slash_name("mcp"), "mcp");
        assert_eq!(canonical_slash_name("mcps"), "mcp");
        assert_eq!(canonical_slash_name("MCPS"), "mcp");
        assert_eq!(canonical_slash_name("q"), "quit");
        assert_eq!(canonical_slash_name("exit"), "quit");
        assert_eq!(canonical_slash_name("teams"), "team-board");
        assert_eq!(canonical_slash_name("yolo"), "yes");
        assert_eq!(canonical_slash_name("interject"), "steer");
        assert_eq!(canonical_slash_name("unknown"), "unknown");
    }
}

#[cfg(test)]
mod daemon_project_pointer_tests {
    use super::*;
    use crate::dialogs::{DialogId, DialogStack};
    use crate::display_preferences::DisplayPreferencesBackend;
    use crate::view::{HitMap, ProjectPicker};
    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    struct NoopPreferences;

    impl DisplayPreferencesBackend for NoopPreferences {
        fn reduce_motion(&self) -> Result<bool, String> {
            Ok(false)
        }
        fn set_reduce_motion(&self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
        fn message_roles(&self) -> Result<bool, String> {
            Ok(true)
        }
        fn set_message_roles(&self, _enabled: bool) -> Result<(), String> {
            Ok(())
        }
    }

    fn fake_daemon() -> MainDaemon {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut chunk).unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..count]);
            }
            let body = r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let client = crate::daemon_client::DaemonClient::connect(endpoint).unwrap();
        let (reply_tx, replies) = std::sync::mpsc::channel();
        let pump = crate::event_pump::EventPump::new();
        MainDaemon {
            client,
            commands: CommandSender(WorkerInbox::new()),
            replies,
            reply_tx,
            wake: pump.wake_sender(),
        }
    }

    fn left_down(column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn session(id: SessionId, workspace: &str) -> SessionSummary {
        SessionSummary {
            id,
            parent_session_id: None,
            title: Some("session".to_owned()),
            workspace_path: workspace.to_owned(),
            mode: Mode::Code,
            status: blora_types::SessionStatus::Active,
            updated_at: chrono::Utc::now(),
            last_sequence: 0,
            latest_run_status: None,
            has_user_input: true,
        }
    }

    #[test]
    fn pending_submission_keeps_state_polling_until_ledger_confirms() {
        assert_eq!(
            poll_refresh_mode(false, true, true),
            RefreshMode::State,
            "a finished run whose ledger entry is not terminal yet must still poll run status"
        );
        assert_eq!(poll_interval(false, true), Duration::from_secs(1));
        assert_eq!(
            poll_refresh_mode(false, false, true),
            RefreshMode::Projection
        );
        assert_eq!(poll_interval(false, false), Duration::from_secs(3));
    }

    #[test]
    fn clicking_sidebar_project_header_opens_project_picker_in_daemon_tui() {
        let daemon = fake_daemon();
        let permissions = NoopPreferences;
        let mut ui = Ui::default();
        let mut input = String::new();
        let mut status = String::new();
        let mut notice = None;
        let mut scroll = 0usize;
        let mut sidebar = crate::view::SidebarState::default();
        let mut picker = None;
        let coordinator = crate::session_picker::PickerCoordinator::new(2);
        let sessions = vec![session(SessionId::generate(), "/workspace/project")];
        let mut menu = None;
        let mut question = None;
        let mut permission = blora_policy::PermissionMode::Ask;
        let mut confirmed_permission = blora_policy::PermissionMode::Ask;
        let mut right = crate::right_panel::RightPanel::default();
        let mut context = None;
        let mut git_dialog = None;
        let mut slash_selected = 0usize;
        let mut stack = DialogStack::default();
        let mut project_picker = None;
        let mut folder_picker = None;
        let mut mcp_dialog = None;
        let mut settings_dialog = None;
        let mut provider_dialog = None;
        let mut add_dialog = None;
        let mut provider_jobs = crate::provider_jobs::ProviderJobs::default();
        let mut theme_dialog = None;
        let mut connect_dialog = None;
        let mut permission_dialog = None;
        let mut harness_dialog = None;
        let mut tool_dialog = None;
        let mut tool_detail_dialog = None;
        let mut onboarding = None;
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        let mut search = None;

        let mut hits = HitMap::default();
        hits.project_picker = Some(Rect::new(2, 6, 10, 1));
        let event = left_down(3, 6);
        std::thread::scope(|scope| {
            ui.event(
                &daemon,
                event,
                &hits,
                &mut input,
                &mut status,
                &mut notice,
                &mut scroll,
                &mut sidebar,
                &mut picker,
                &coordinator,
                &sessions,
                &mut menu,
                None,
                &mut question,
                std::path::Path::new("/workspace/project"),
                &mut permission,
                &mut right,
                &mut context,
                &mut git_dialog,
                &mut slash_selected,
                DaemonDialogTargets {
                    top_dialog: stack.top(),
                    dialog_stack: &mut stack,
                    mcp_dialog: &mut mcp_dialog,
                    settings_dialog: &mut settings_dialog,
                    provider_dialog: &mut provider_dialog,
                    add_dialog: &mut add_dialog,
                    provider_jobs: &mut provider_jobs,
                    scope,
                    theme_dialog: &mut theme_dialog,
                    connect_dialog: &mut connect_dialog,
                    permission_dialog: &mut permission_dialog,
                    confirmed_permission: &mut confirmed_permission,
                    harness_dialog: &mut harness_dialog,
                    project_picker: &mut project_picker,
                    folder_picker: &mut folder_picker,
                    tool_dialog: &mut tool_dialog,
                    tool_detail_dialog: &mut tool_detail_dialog,
                    onboarding: &mut onboarding,
                    image_zoom: &mut None,
                    logged_in: false,
                    display_preferences: &permissions,
                    reduce_motion: &mut reduce_motion,
                    message_roles: &mut message_roles,
                    hide_tools: &mut hide_tools,
                    model: &mut model,
                    provider: &mut provider,
                    search: &mut search,
                },
            );
        });
        assert!(project_picker.is_some(), "status: {status}");
        assert_eq!(stack.top(), Some(DialogId::Project));
    }

    #[test]
    fn clicking_header_mode_button_opens_mode_menu_in_daemon_tui() {
        let daemon = fake_daemon();
        let permissions = NoopPreferences;
        let mut ui = Ui::default();
        let mut input = String::new();
        let mut status = String::new();
        let mut notice = None;
        let mut scroll = 0usize;
        let mut sidebar = crate::view::SidebarState::default();
        let mut picker = None;
        let coordinator = crate::session_picker::PickerCoordinator::new(2);
        let sessions = vec![session(SessionId::generate(), "/workspace/project")];
        let mut menu = None;
        let mut question = None;
        let mut permission = blora_policy::PermissionMode::Ask;
        let mut confirmed_permission = blora_policy::PermissionMode::Ask;
        let mut right = crate::right_panel::RightPanel::default();
        let mut context = None;
        let mut git_dialog = None;
        let mut slash_selected = 0usize;
        let mut stack = DialogStack::default();
        let mut project_picker = None;
        let mut folder_picker = None;
        let mut mcp_dialog = None;
        let mut settings_dialog = None;
        let mut provider_dialog = None;
        let mut add_dialog = None;
        let mut provider_jobs = crate::provider_jobs::ProviderJobs::default();
        let mut theme_dialog = None;
        let mut connect_dialog = None;
        let mut permission_dialog = None;
        let mut harness_dialog = None;
        let mut tool_dialog = None;
        let mut tool_detail_dialog = None;
        let mut onboarding = None;
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        let mut search = None;

        let mut hits = HitMap::default();
        hits.mode = Some(Rect::new(2, 0, 6, 1));
        let event = left_down(3, 0);
        std::thread::scope(|scope| {
            ui.event(
                &daemon,
                event,
                &hits,
                &mut input,
                &mut status,
                &mut notice,
                &mut scroll,
                &mut sidebar,
                &mut picker,
                &coordinator,
                &sessions,
                &mut menu,
                None,
                &mut question,
                std::path::Path::new("/workspace/project"),
                &mut permission,
                &mut right,
                &mut context,
                &mut git_dialog,
                &mut slash_selected,
                DaemonDialogTargets {
                    top_dialog: stack.top(),
                    dialog_stack: &mut stack,
                    mcp_dialog: &mut mcp_dialog,
                    settings_dialog: &mut settings_dialog,
                    provider_dialog: &mut provider_dialog,
                    add_dialog: &mut add_dialog,
                    provider_jobs: &mut provider_jobs,
                    scope,
                    theme_dialog: &mut theme_dialog,
                    connect_dialog: &mut connect_dialog,
                    permission_dialog: &mut permission_dialog,
                    confirmed_permission: &mut confirmed_permission,
                    harness_dialog: &mut harness_dialog,
                    project_picker: &mut project_picker,
                    folder_picker: &mut folder_picker,
                    tool_dialog: &mut tool_dialog,
                    tool_detail_dialog: &mut tool_detail_dialog,
                    onboarding: &mut onboarding,
                    image_zoom: &mut None,
                    logged_in: false,
                    display_preferences: &permissions,
                    reduce_motion: &mut reduce_motion,
                    message_roles: &mut message_roles,
                    hide_tools: &mut hide_tools,
                    model: &mut model,
                    provider: &mut provider,
                    search: &mut search,
                },
            );
        });
        assert!(menu.is_some(), "status: {status}");
        assert_eq!(stack.top(), Some(DialogId::Mode));

        // The Settings page is non-modal and keeps the header reachable, so
        // clicking the header mode button there must still open the dialog.
        menu = None;
        stack = DialogStack::default();
        stack.activate(DialogId::Settings);
        settings_dialog = Some(crate::view::SettingsDialog::new(0));
        let event = left_down(3, 0);
        std::thread::scope(|scope| {
            ui.event(
                &daemon,
                event,
                &hits,
                &mut input,
                &mut status,
                &mut notice,
                &mut scroll,
                &mut sidebar,
                &mut picker,
                &coordinator,
                &sessions,
                &mut menu,
                None,
                &mut question,
                std::path::Path::new("/workspace/project"),
                &mut permission,
                &mut right,
                &mut context,
                &mut git_dialog,
                &mut slash_selected,
                DaemonDialogTargets {
                    top_dialog: stack.top(),
                    dialog_stack: &mut stack,
                    mcp_dialog: &mut mcp_dialog,
                    settings_dialog: &mut settings_dialog,
                    provider_dialog: &mut provider_dialog,
                    add_dialog: &mut add_dialog,
                    provider_jobs: &mut provider_jobs,
                    scope,
                    theme_dialog: &mut theme_dialog,
                    connect_dialog: &mut connect_dialog,
                    permission_dialog: &mut permission_dialog,
                    confirmed_permission: &mut confirmed_permission,
                    harness_dialog: &mut harness_dialog,
                    project_picker: &mut project_picker,
                    folder_picker: &mut folder_picker,
                    tool_dialog: &mut tool_dialog,
                    tool_detail_dialog: &mut tool_detail_dialog,
                    onboarding: &mut onboarding,
                    image_zoom: &mut None,
                    logged_in: false,
                    display_preferences: &permissions,
                    reduce_motion: &mut reduce_motion,
                    message_roles: &mut message_roles,
                    hide_tools: &mut hide_tools,
                    model: &mut model,
                    provider: &mut provider,
                    search: &mut search,
                },
            );
        });
        assert!(menu.is_some(), "status: {status}");
        assert_eq!(stack.top(), Some(DialogId::Mode));
        assert!(settings_dialog.is_some());

        // Clicking the red close control must dismiss the mode dialog.
        hits.traffic_lights[0] = Some(Rect::new(20, 5, 1, 1));
        let event = left_down(20, 5);
        std::thread::scope(|scope| {
            ui.event(
                &daemon,
                event,
                &hits,
                &mut input,
                &mut status,
                &mut notice,
                &mut scroll,
                &mut sidebar,
                &mut picker,
                &coordinator,
                &sessions,
                &mut menu,
                None,
                &mut question,
                std::path::Path::new("/workspace/project"),
                &mut permission,
                &mut right,
                &mut context,
                &mut git_dialog,
                &mut slash_selected,
                DaemonDialogTargets {
                    top_dialog: stack.top(),
                    dialog_stack: &mut stack,
                    mcp_dialog: &mut mcp_dialog,
                    settings_dialog: &mut settings_dialog,
                    provider_dialog: &mut provider_dialog,
                    add_dialog: &mut add_dialog,
                    provider_jobs: &mut provider_jobs,
                    scope,
                    theme_dialog: &mut theme_dialog,
                    connect_dialog: &mut connect_dialog,
                    permission_dialog: &mut permission_dialog,
                    confirmed_permission: &mut confirmed_permission,
                    harness_dialog: &mut harness_dialog,
                    project_picker: &mut project_picker,
                    folder_picker: &mut folder_picker,
                    tool_dialog: &mut tool_dialog,
                    tool_detail_dialog: &mut tool_detail_dialog,
                    onboarding: &mut onboarding,
                    image_zoom: &mut None,
                    logged_in: false,
                    display_preferences: &permissions,
                    reduce_motion: &mut reduce_motion,
                    message_roles: &mut message_roles,
                    hide_tools: &mut hide_tools,
                    model: &mut model,
                    provider: &mut provider,
                    search: &mut search,
                },
            );
        });
        assert!(menu.is_none(), "status: {status}");
    }

    #[test]
    fn session_and_provider_traffic_lights_work_in_daemon_tui() {
        let daemon = fake_daemon();
        let permissions = NoopPreferences;
        let mut ui = Ui::default();
        let mut input = String::new();
        let mut status = String::new();
        let mut notice = None;
        let mut scroll = 0usize;
        let mut sidebar = crate::view::SidebarState::default();
        let coordinator = crate::session_picker::PickerCoordinator::new(2);
        let active = SessionId::generate();
        let sessions = vec![session(active.clone(), "/workspace/project")];
        let mut picker = Some(crate::session_picker::SessionPicker::new(
            &sessions,
            Some(&active),
            coordinator.next_generation(),
        ));
        let mut menu = None;
        let mut question = None;
        let mut permission = blora_policy::PermissionMode::Ask;
        let mut confirmed_permission = blora_policy::PermissionMode::Ask;
        let mut right = crate::right_panel::RightPanel::default();
        let mut context = None;
        let mut git_dialog = None;
        let mut slash_selected = 0usize;
        let mut stack = DialogStack::default();
        stack.activate(DialogId::Session);
        let mut project_picker = None;
        let mut folder_picker = None;
        let mut mcp_dialog = None;
        let mut settings_dialog = None;
        let mut provider_dialog = None;
        let mut add_dialog = None;
        let mut provider_jobs = crate::provider_jobs::ProviderJobs::default();
        let mut theme_dialog = None;
        let mut connect_dialog = None;
        let mut permission_dialog = None;
        let mut harness_dialog = None;
        let mut tool_dialog = None;
        let mut tool_detail_dialog = None;
        let mut onboarding = None;
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        let mut search = None;

        let mut hits = HitMap::default();
        hits.traffic_lights[0] = Some(Rect::new(2, 4, 1, 1));
        hits.traffic_lights[1] = Some(Rect::new(4, 4, 1, 1));
        hits.traffic_lights[2] = Some(Rect::new(6, 4, 1, 1));
        macro_rules! click {
            ($column:expr, $row:expr) => {{
                let event = left_down($column, $row);
                std::thread::scope(|scope| {
                    ui.event(
                        &daemon,
                        event,
                        &hits,
                        &mut input,
                        &mut status,
                        &mut notice,
                        &mut scroll,
                        &mut sidebar,
                        &mut picker,
                        &coordinator,
                        &sessions,
                        &mut menu,
                        None,
                        &mut question,
                        std::path::Path::new("/workspace/project"),
                        &mut permission,
                        &mut right,
                        &mut context,
                        &mut git_dialog,
                        &mut slash_selected,
                        DaemonDialogTargets {
                            top_dialog: stack.top(),
                            dialog_stack: &mut stack,
                            mcp_dialog: &mut mcp_dialog,
                            settings_dialog: &mut settings_dialog,
                            provider_dialog: &mut provider_dialog,
                            add_dialog: &mut add_dialog,
                            provider_jobs: &mut provider_jobs,
                            scope,
                            theme_dialog: &mut theme_dialog,
                            connect_dialog: &mut connect_dialog,
                            permission_dialog: &mut permission_dialog,
                            confirmed_permission: &mut confirmed_permission,
                            harness_dialog: &mut harness_dialog,
                            project_picker: &mut project_picker,
                            folder_picker: &mut folder_picker,
                            tool_dialog: &mut tool_dialog,
                            tool_detail_dialog: &mut tool_detail_dialog,
                            onboarding: &mut onboarding,
                            image_zoom: &mut None,
                            logged_in: false,
                            display_preferences: &permissions,
                            reduce_motion: &mut reduce_motion,
                            message_roles: &mut message_roles,
                            hide_tools: &mut hide_tools,
                            model: &mut model,
                            provider: &mut provider,
                            search: &mut search,
                        },
                    );
                });
            }};
        }

        // Session picker: yellow minimizes, green restores/fullscreens, red closes.
        click!(4, 4);
        assert!(picker.as_ref().is_some_and(|picker| picker.minimized));
        click!(6, 4);
        assert!(picker.as_ref().is_some_and(|picker| !picker.minimized));
        click!(6, 4);
        assert!(picker.as_ref().is_some_and(|picker| picker.fullscreen));
        click!(2, 4);
        assert!(picker.is_none());

        // Provider dialog (model selector) uses the same window controls.
        stack = DialogStack::default();
        stack.activate(DialogId::Provider);
        provider_dialog = Some(crate::provider_dialog::open_provider_dialog(
            "crewrouter",
            "",
            false,
        ));
        click!(4, 4);
        assert!(
            provider_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.minimized)
        );
        click!(6, 4);
        assert!(
            provider_dialog
                .as_ref()
                .is_some_and(|dialog| !dialog.minimized)
        );
        click!(2, 4);
        assert!(provider_dialog.is_none());
    }

    #[test]
    fn image_zoom_closes_on_left_click_or_escape() {
        let mut image_zoom = Some(crate::view::ImageZoomDialog::new(
            crate::view::ImageTarget::image(
                std::path::PathBuf::from("photo.png"),
                "photo.png".to_owned(),
            ),
        ));
        assert!(!image_zoom.as_ref().unwrap().fullscreen);
        toggle_image_zoom_fullscreen(&mut image_zoom);
        assert!(image_zoom.as_ref().unwrap().fullscreen);
        toggle_image_zoom_fullscreen(&mut image_zoom);
        assert!(!image_zoom.as_ref().unwrap().fullscreen);

        let left = Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 2,
            row: 4,
            modifiers: KeyModifiers::NONE,
        });
        assert!(close_image_zoom_event(&left, &mut image_zoom));
        assert!(image_zoom.is_none());

        image_zoom = Some(crate::view::ImageZoomDialog::new(
            crate::view::ImageTarget::image(
                std::path::PathBuf::from("photo.png"),
                "photo.png".to_owned(),
            ),
        ));
        assert!(close_image_zoom_event(
            &Event::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Esc,
                KeyModifiers::NONE,
            )),
            &mut image_zoom
        ));
        assert!(image_zoom.is_none());

        image_zoom = Some(crate::view::ImageZoomDialog::new(
            crate::view::ImageTarget::image(
                std::path::PathBuf::from("photo.png"),
                "photo.png".to_owned(),
            ),
        ));
        assert!(close_image_zoom_event(
            &Event::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('x'),
                KeyModifiers::NONE,
            )),
            &mut image_zoom
        ));
        assert!(image_zoom.is_some());
    }

    struct DaemonTestUi {
        daemon: MainDaemon,
        permissions: NoopPreferences,
        ui: Ui,
        input: String,
        status: String,
        notice: Option<String>,
        scroll: usize,
        sidebar: crate::view::SidebarState,
        picker: Option<crate::session_picker::SessionPicker>,
        coordinator: crate::session_picker::PickerCoordinator,
        sessions: Vec<SessionSummary>,
        menu: Option<crate::view::ModeMenu>,
        question: Option<crate::question::QuestionForm>,
        permission: blora_policy::PermissionMode,
        confirmed_permission: blora_policy::PermissionMode,
        right: crate::right_panel::RightPanel,
        context: Option<crate::view::ContextDialog>,
        git_dialog: Option<crate::view::GitDialog>,
        slash_selected: usize,
        stack: DialogStack,
        project_picker: Option<ProjectPicker>,
        folder_picker: Option<crate::view::FolderPicker>,
        mcp_dialog: Option<crate::view::McpDialog>,
        settings_dialog: Option<crate::view::SettingsDialog>,
        provider_dialog: Option<crate::view::ProviderDialog>,
        add_dialog: Option<crate::view::AddProviderDialog>,
        provider_jobs: crate::provider_jobs::ProviderJobs,
        theme_dialog: Option<crate::view::ThemeDialog>,
        connect_dialog: Option<crate::view::ConnectDialog>,
        permission_dialog: Option<crate::view::PermissionDialog>,
        harness_dialog: Option<crate::view::HarnessDialog>,
        tool_dialog: Option<crate::view::ToolDialog>,
        tool_detail_dialog: Option<crate::view::ToolDetailDialog>,
        onboarding: Option<crate::onboarding::Onboarding>,
        image_zoom: Option<crate::view::ImageZoomDialog>,
        reduce_motion: bool,
        message_roles: bool,
        hide_tools: bool,
        model: String,
        provider: String,
        search: Option<String>,
    }

    impl DaemonTestUi {
        fn new(active: Option<SessionId>) -> Self {
            let sessions = active
                .clone()
                .map(|id| vec![session(id, "/workspace/project")])
                .unwrap_or_default();
            let mut ui = Ui::default();
            ui.active = active;
            Self {
                daemon: fake_daemon(),
                permissions: NoopPreferences,
                ui,
                input: String::new(),
                status: String::new(),
                notice: None,
                scroll: 0,
                sidebar: crate::view::SidebarState::default(),
                picker: None,
                coordinator: crate::session_picker::PickerCoordinator::new(2),
                sessions,
                menu: None,
                question: None,
                permission: blora_policy::PermissionMode::Ask,
                confirmed_permission: blora_policy::PermissionMode::Ask,
                right: crate::right_panel::RightPanel::default(),
                context: None,
                git_dialog: None,
                slash_selected: 0,
                stack: DialogStack::default(),
                project_picker: None,
                folder_picker: None,
                mcp_dialog: None,
                settings_dialog: None,
                provider_dialog: None,
                add_dialog: None,
                provider_jobs: crate::provider_jobs::ProviderJobs::default(),
                theme_dialog: None,
                connect_dialog: None,
                permission_dialog: None,
                harness_dialog: None,
                tool_dialog: None,
                tool_detail_dialog: None,
                onboarding: None,
                image_zoom: None,
                reduce_motion: false,
                message_roles: true,
                hide_tools: false,
                model: String::new(),
                provider: String::new(),
                search: None,
            }
        }

        fn send(&mut self, event: Event, hits: &HitMap) {
            let workspace = std::path::Path::new("/workspace/project");
            let this = &mut *self;
            std::thread::scope(|scope| {
                this.ui.event(
                    &this.daemon,
                    event,
                    hits,
                    &mut this.input,
                    &mut this.status,
                    &mut this.notice,
                    &mut this.scroll,
                    &mut this.sidebar,
                    &mut this.picker,
                    &this.coordinator,
                    &this.sessions,
                    &mut this.menu,
                    None,
                    &mut this.question,
                    workspace,
                    &mut this.permission,
                    &mut this.right,
                    &mut this.context,
                    &mut this.git_dialog,
                    &mut this.slash_selected,
                    DaemonDialogTargets {
                        top_dialog: this.stack.top(),
                        dialog_stack: &mut this.stack,
                        mcp_dialog: &mut this.mcp_dialog,
                        settings_dialog: &mut this.settings_dialog,
                        provider_dialog: &mut this.provider_dialog,
                        add_dialog: &mut this.add_dialog,
                        provider_jobs: &mut this.provider_jobs,
                        scope,
                        theme_dialog: &mut this.theme_dialog,
                        connect_dialog: &mut this.connect_dialog,
                        permission_dialog: &mut this.permission_dialog,
                        confirmed_permission: &mut this.confirmed_permission,
                        harness_dialog: &mut this.harness_dialog,
                        project_picker: &mut this.project_picker,
                        folder_picker: &mut this.folder_picker,
                        tool_dialog: &mut this.tool_dialog,
                        tool_detail_dialog: &mut this.tool_detail_dialog,
                        onboarding: &mut this.onboarding,
                        image_zoom: &mut this.image_zoom,
                        logged_in: false,
                        display_preferences: &this.permissions,
                        reduce_motion: &mut this.reduce_motion,
                        message_roles: &mut this.message_roles,
                        hide_tools: &mut this.hide_tools,
                        model: &mut this.model,
                        provider: &mut this.provider,
                        search: &mut this.search,
                    },
                );
            });
        }

        fn click(&mut self, hits: &HitMap, column: u16, row: u16) {
            self.send(left_down(column, row), hits);
        }

        fn queued_commands(&self) -> Vec<Command> {
            self.daemon.commands.0.lock().commands.drain(..).collect()
        }
    }

    #[test]
    fn transcript_jump_bottom_click_scrolls_to_latest_in_daemon_tui() {
        let mut t = DaemonTestUi::new(Some(SessionId::generate()));
        let mut hits = HitMap::default();
        hits.transcript_jump_bottom = Some(Rect::new(10, 8, 4, 1));
        t.scroll = 42;
        t.click(&hits, 11, 8);
        assert_eq!(t.scroll, 0);
    }

    #[test]
    fn slash_menu_click_executes_in_daemon_tui() {
        let mut t = DaemonTestUi::new(Some(SessionId::generate()));
        t.input = "/sett".to_owned();
        let matches = crate::slash::matches(&t.input);
        let index = matches
            .iter()
            .position(|command| command.name == "settings")
            .expect("settings command is offered");
        let mut hits = HitMap::default();
        hits.slash_open = true;
        hits.slash_rows.push((Rect::new(2, 10, 20, 1), index));
        t.click(&hits, 3, 10);
        assert!(
            t.settings_dialog.is_some(),
            "clicking the slash row must open settings; status: {}",
            t.status
        );
        assert_eq!(t.stack.top(), Some(DialogId::Settings));
    }

    #[test]
    fn approval_buttons_click_dispatches_in_daemon_tui() {
        let active = SessionId::generate();
        let mut t = DaemonTestUi::new(Some(active.clone()));
        let approval_id = blora_types::ApprovalId::generate();
        t.ui.approvals = vec![crate::approval_backend::ApprovalSummary {
            id: approval_id.clone(),
            session_id: active.clone(),
            summary: "run".to_owned(),
            status: "pending".to_owned(),
        }];
        let mut hits = HitMap::default();
        hits.hints
            .push((Rect::new(4, 20, 8, 1), crate::view::HintAction::Allow));
        hits.deny = Some(Rect::new(14, 20, 8, 1));
        t.click(&hits, 5, 20);
        let commands = t.queued_commands();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            Command::Approval(id, got, allow) => {
                assert_eq!(id, &active);
                assert_eq!(got, approval_id.as_str());
                assert!(*allow);
            }
            _ => panic!("expected approval command"),
        }
        t.click(&hits, 15, 20);
        let commands = t.queued_commands();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            Command::Approval(id, got, allow) => {
                assert_eq!(id, &active);
                assert_eq!(got, approval_id.as_str());
                assert!(!*allow);
            }
            _ => panic!("expected approval command"),
        }
    }

    #[test]
    fn local_controls_stay_clickable_while_switching_sessions() {
        let mut t = DaemonTestUi::new(Some(SessionId::generate()));
        t.ui.switching = true;
        let mut hits = HitMap::default();
        hits.sidebar_rows
            .push((Rect::new(2, 4, 10, 1), crate::view::Hit::SidebarSettings));
        t.click(&hits, 3, 4);
        assert!(
            t.settings_dialog.is_some(),
            "settings must open during a session switch; status: {}",
            t.status
        );
    }
}

fn active_session_workspace(
    sessions: &[SessionSummary],
    active: Option<&SessionId>,
) -> std::path::PathBuf {
    active
        .and_then(|id| sessions.iter().find(|row| &row.id == id))
        .map(|row| std::path::PathBuf::from(&row.workspace_path))
        .unwrap_or_else(|| {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        })
}
