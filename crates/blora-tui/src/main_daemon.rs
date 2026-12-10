// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

use blora_session::SessionProjection;
use blora_storage::SessionSummary;
use blora_types::{Mode, SessionId};

use crate::approval_backend::{ApprovalBackend, ApprovalSummary};
use crate::daemon_client::{ClientLease, DaemonClient, DaemonClientError, EventStreamMessage};
use crate::main_daemon_git as git;
use crate::session_lifecycle::open_mode_menu as mode_menu;
use crate::session_picker::SessionPickerBackend;

pub(crate) struct ViewUpdate {
    pub sessions: Vec<SessionSummary>,
    pub active: SessionId,
    pub projection: Option<SessionProjection>,
    pub approvals: Vec<ApprovalSummary>,
    pub interrupted: bool,
    pub recovery_blocked: bool,
    pub running: bool,
    pub agent_error: Option<String>,
    /// Remembered provider/model for the active session's workspace, keyed by
    /// workspace; `None` while the daemon has not answered yet.
    pub workspace_default: Option<(String, Option<(String, String)>)>,
}

pub(crate) enum Command {
    Select(SessionId),
    Create(Option<SessionId>, Mode),
    Submit(
        SessionId,
        String,
        blora_policy::PermissionMode,
        String,
        String,
    ),
    Cancel(SessionId),
    Steer(SessionId, String),
    Compact(SessionId),
    Checkpoint(SessionId),
    Refresh,
    AgentSteer(String, String),
    AgentCancel(String),
    AgentResume(String, String),
    CreateTask {
        id: SessionId,
        title: String,
        prompt: String,
        delay_seconds: u64,
        cron: Option<String>,
        auto_approve: bool,
    },
    PumpTasks,
    Mode(SessionId, Mode),
    Harness(SessionId, blora_types::HarnessKind),
    Approval(SessionId, String, bool),
    Answer(SessionId, String, Option<String>),
    Exit(&'static str),
    Query(SessionId, String, String),
    CrewRoute(SessionId, String, String),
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
    Browse(SessionId, String),
    Save(SessionId, String, String, String),
    GitPanel(SessionId, git::Request),
    GitCommit(SessionId, String, Vec<String>),
    GitSync(SessionId, &'static str),
    Usage(SessionId),
    LoadSettings,
    DaemonStatus,
    RestartDaemon(std::path::PathBuf),
    StopDaemon {
        stop_running: bool,
    },
}

pub(crate) enum Reply {
    View(Box<ViewUpdate>),
    Status(String),
    CrewRouted(String, Result<String, String>),
    Panel(String),
    SettingsSnapshot(serde_json::Value),
    Exited,
    ExitRejected(String),
    RecoveryReview(SessionId, String, String),
    Document(SessionId, String, String, String),
    Directory(
        SessionId,
        Result<crate::daemon_client::DirectoryListing, String>,
    ),
    Saved(SessionId, String, String, String),
    Usage(SessionId, blora_storage::UsageActivity),
    GitPanel(SessionId, Box<Result<git::Response, String>>),
    GitIndicator(SessionId, Option<crate::view::GitStatusInfo>),
    DaemonStatus(Box<Result<crate::daemon_client::DaemonRuntimeStatus, String>>),
    DaemonRestarted(Result<(), String>),
    DaemonStopped(Result<(), String>),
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
    pub commands: SyncSender<Command>,
    pub replies: Receiver<Reply>,
}

impl MainDaemon {
    pub fn spawn(client: DaemonClient) -> Self {
        let client_handle = client.clone();
        let (commands, cmd_rx) = mpsc::sync_channel(16);
        let (reply_tx, replies) = mpsc::sync_channel(16);
        std::thread::spawn(move || {
            let mut worker = Worker {
                client,
                tx: reply_tx,
                attached: None,
                last_view: None,
                workspace_default: None,
            };
            let mut checked = Instant::now();
            loop {
                match cmd_rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(command) => {
                        if !worker.command(command) {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                let poll_every = if worker.attached.as_ref().is_some_and(|a| a.running) {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(3)
                };
                if worker.events_changed() || checked.elapsed() >= poll_every {
                    checked = Instant::now();
                    if let Err(error) = worker.update()
                        && !worker.send(Reply::Status(error))
                    {
                        break;
                    }
                }
            }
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
        }
    }
}

struct Worker {
    client: DaemonClient,
    tx: SyncSender<Reply>,
    attached: Option<Attached>,
    last_view: Option<(
        SessionId,
        u64,
        bool,
        bool,
        usize,
        usize,
        Option<String>,
        Option<(String, Option<(String, String)>)>,
    )>,
    /// Workspace key and the default fetched for it. `None` value means the
    /// daemon has no default (or could not answer) for this workspace.
    workspace_default: Option<(String, Option<(String, String)>)>,
}

impl Worker {
    fn send(&self, reply: Reply) -> bool {
        self.tx.send(reply).is_ok()
    }

    fn events_changed(&mut self) -> bool {
        let Some(active) = &self.attached else {
            return false;
        };
        let mut changed = false;
        for event in active.events.try_iter().take(128) {
            changed |= match event {
                EventStreamMessage::Event(item) => {
                    item["type"] == "resync_required"
                        || item["sequence"]
                            .as_u64()
                            .is_some_and(|sequence| sequence > active.projection.last_sequence)
                }
                EventStreamMessage::Disconnected(_) => true,
            };
        }
        changed
    }

    fn select(&mut self, id: SessionId) -> Result<(), String> {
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
        let events = self
            .client
            .subscribe_events(id.to_string(), snapshot.last_sequence);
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

    fn update(&mut self) -> Result<(), String> {
        let Some(active) = &mut self.attached else {
            return Ok(());
        };
        if active.renewed.elapsed() >= Duration::from_secs((active.lease.lease_seconds / 2).max(1))
        {
            active.lease = self
                .client
                .heartbeat(active.id.as_str(), &active.lease.client_id)
                .map_err(text)?;
            active.renewed = Instant::now();
        }
        let sessions = self.client.session_summaries()?;
        let row = sessions
            .iter()
            .find(|row| row.id == active.id)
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
        active.interrupted = interrupted;
        let mut terminal_notice = None;
        if let Some(request) = &active.pending_request {
            match self.client.run_status(active.id.as_str(), request) {
                Ok(status)
                    if status.session_id == active.id.as_str() && status.request_id == *request =>
                {
                    if matches!(
                        status.status.as_str(),
                        "succeeded" | "failed" | "cancelled" | "interrupted"
                    ) {
                        terminal_notice = Some(format!("Run {request}: {}", status.status));
                        active.interrupted |= status.status == "interrupted";
                        active.pending_request = None;
                        active.replacement = None;
                        active.recovery = None;
                    }
                }
                Ok(_) => return Err("daemon returned mismatched run status".into()),
                Err(DaemonClientError::Http { status: 404, .. }) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        let approvals =
            if active.interrupted || row.latest_run_status.as_deref() != Some("waiting_approval") {
                Vec::new()
            } else {
                ApprovalBackend::pending_approvals(&self.client, active.id.as_str())?
            };
        if active.projection.session.is_none()
            || row.last_sequence != active.projection.last_sequence
        {
            if row.last_sequence < active.projection.last_sequence {
                return Err("daemon 会话历史序号回退；请重新附着".into());
            }
            if let Err(error) = self.client.advance_canonical_projection(
                &active.id,
                row.last_sequence,
                &mut active.projection,
            ) {
                active.projection = SessionProjection::new();
                return Err(error.to_string());
            }
        }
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
        let mut projection = active.projection.clone();
        let mut agent_notice = None;
        let mut agent_control_error = None;
        if !projection.subagents.is_empty() {
            match crate::daemon_ui::refresh_agent_details(
                crate::daemon_ui::AgentDetailsSource::Daemon,
                self.client.list_agent_details(active.id.as_str()),
                &mut projection.subagents,
            ) {
                crate::daemon_ui::AgentDetailsRefresh::Forbidden(error) => {
                    agent_notice = Some(error.clone());
                    agent_control_error = Some(error);
                }
                crate::daemon_ui::AgentDetailsRefresh::Unchanged
                | crate::daemon_ui::AgentDetailsRefresh::Updated => {}
            }
        }
        let fingerprint = (
            active.id.clone(),
            row.last_sequence,
            running,
            active.interrupted,
            approvals.len(),
            sessions.len(),
            agent_control_error.clone(),
            self.workspace_default.clone(),
        );
        if self.last_view.as_ref() != Some(&fingerprint)
            || terminal_notice.is_some()
            || agent_notice.is_some()
        {
            self.last_view = Some(fingerprint);
            let update = ViewUpdate {
                active: active.id.clone(),
                projection: Some(projection),
                approvals,
                interrupted: active.interrupted,
                recovery_blocked: active.interrupted && active.replacement.is_none(),
                running,
                sessions,
                agent_error: agent_control_error,
                workspace_default: self.workspace_default.clone(),
            };
            if !self.send(Reply::View(Box::new(update))) {
                return Err("terminal closed".into());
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

    fn active(&self, id: &SessionId) -> Result<&Attached, String> {
        self.attached
            .as_ref()
            .filter(|active| &active.id == id)
            .ok_or_else(|| "会话已切换或尚未附着".into())
    }

    fn command(&mut self, command: Command) -> bool {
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
                Command::CrewRoute(id, model_id, workspace) => {
                    let result = (|| -> Result<String, String> {
                        let sequence = self.active(&id)?.projection.last_sequence;
                        let status = crate::provider_dialog::apply_crew_route(&model_id)?;
                        let routed = self.client.set_session_routing_at(
                            id.as_str(),
                            "crewrouter",
                            &model_id,
                            Some(sequence),
                        );
                        if routed.is_ok() {
                            // Remember the explicit choice for the workspace's
                            // next new session; routing already succeeded, so a
                            // preferences failure must not fail the switch.
                            if self
                                .client
                                .update_tui_workspace_default(&workspace, "crewrouter", &model_id)
                                .is_ok()
                            {
                                self.workspace_default = Some((
                                    workspace,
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
                            Some(mode.as_str()),
                        )
                        .map_err(text)?;
                    let id = SessionId::parse(body["id"].as_str().ok_or("daemon 未返回会话 ID")?)
                        .map_err(text)?;
                    self.select(id)?;
                }
                Command::Submit(id, prompt, permission, provider, model) => {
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
                        self.client.steer(id.as_str(), &prompt).map_err(text)?;
                    } else {
                        let request =
                            replacement.unwrap_or_else(|| SessionId::generate().to_string());
                        self.attached.as_mut().unwrap().pending_request = Some(request.clone());
                        match self
                            .client
                            .submit_main_run(&id, &request, &prompt, permission, &provider, &model)
                        {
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
                }
                Command::Cancel(id) => {
                    self.active(&id)?;
                    let status = match self.client.cancel_session(id.as_str()) {
                        Ok(_) => "已请求取消当前运行".to_owned(),
                        Err(error) => text(error),
                    };
                    self.send(Reply::Status(status));
                }
                Command::Steer(id, message) => {
                    self.active(&id)?;
                    self.client.steer(id.as_str(), &message).map_err(text)?;
                    self.send(Reply::Status("已排队插话，将在下一轮送达".into()));
                }
                Command::Compact(id) => {
                    self.active(&id)?;
                    self.client.compact_session(id.as_str()).map_err(text)?;
                    self.send(Reply::Status("已压缩会话".into()));
                }
                Command::Checkpoint(id) => {
                    self.active(&id)?;
                    self.client
                        .checkpoint_session(id.as_str(), "manual")
                        .map_err(text)?;
                    self.send(Reply::Status("已写入恢复检查点".into()));
                }
                Command::Refresh => {
                    self.update()?;
                }
                Command::AgentSteer(agent, message) => {
                    let response = self.client.steer_agent(&agent, &message).map_err(text)?;
                    let status = if response.queued {
                        format!("已向 {agent} 排队插话")
                    } else {
                        format!("已发送插话：{agent}")
                    };
                    self.send(Reply::Status(status));
                }
                Command::AgentCancel(agent) => {
                    let response = self.client.cancel_agent(&agent).map_err(text)?;
                    let status = if response.terminal() {
                        format!("{agent} 已结束")
                    } else {
                        format!("已请求取消 {agent}")
                    };
                    self.send(Reply::Status(status));
                }
                Command::AgentResume(agent, prompt) => {
                    let response = self.client.resume_agent(&agent, &prompt).map_err(text)?;
                    let status = if response.resumed {
                        format!("已在 {agent} 的原子会话中恢复")
                    } else {
                        format!("已提交恢复请求 {agent}")
                    };
                    self.send(Reply::Status(status));
                }
                Command::CreateTask {
                    id,
                    title,
                    prompt,
                    delay_seconds,
                    cron,
                    auto_approve,
                } => {
                    self.active(&id)?;
                    let task = self
                        .client
                        .create_task(
                            id.as_str(),
                            &title,
                            &prompt,
                            delay_seconds,
                            cron.as_deref(),
                            auto_approve,
                        )
                        .map_err(text)?;
                    self.send(Reply::Status(format!(
                        "已排队 {}（后台自动批准{}；任务仅保存自动批准开关，不继承 plan / auto-edit）",
                        task["id"].as_str().unwrap_or("task"),
                        if auto_approve { "开启" } else { "关闭" },
                    )));
                }
                Command::PumpTasks => {
                    let result = self.client.pump_tasks().map_err(text)?;
                    let pumped = result["pumped"].as_array().map_or(0, Vec::len);
                    self.send(Reply::Status(format!("已调度 {pumped} 个到期任务")));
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
                        "中断结果未知，不会重放工具。请检查完整会话历史、已记录工具、工作区变更与相关外部系统。记录不证明副作用发生或未发生。\n",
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
                    let body = self
                        .client
                        .editable_workspace_file(id.as_str(), &path)
                        .map_err(text)?;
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
                Command::LoadSettings => {
                    let settings = self.client.settings().map_err(text)?;
                    self.send(Reply::SettingsSnapshot(settings));
                }
                Command::DaemonStatus => {
                    let status = self.client.runtime_status().map_err(text);
                    self.send(Reply::DaemonStatus(Box::new(status)));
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
                    let result = restart_daemon(&self.client, &workspace);
                    if result.is_ok() {
                        self.attached = None;
                    }
                    self.send(Reply::DaemonRestarted(result));
                }
                Command::Query(id, query, args) => {
                    self.active(&id)?;
                    let result = match query.as_str() {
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
                            let provider = settings["provider"].as_str().unwrap_or("-");
                            let model = settings["model"].as_str().unwrap_or("-");
                            let exec = settings["exec"].as_str().unwrap_or("local");
                            let network = settings["network"].as_bool().unwrap_or(false);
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

#[derive(Default)]
pub(crate) struct DrainResult {
    pub exit: bool,
    pub changed: bool,
}

pub(crate) struct DaemonDialogTargets<'a, 'scope, 'env> {
    pub top_dialog: Option<crate::dialogs::DialogId>,
    pub dialog_stack: &'a mut crate::dialogs::DialogStack,
    pub settings_dialog: &'a mut Option<crate::view::SettingsDialog>,
    pub provider_dialog: &'a mut Option<crate::view::ProviderDialog>,
    pub add_dialog: &'a mut Option<crate::view::AddProviderDialog>,
    pub provider_jobs: &'a mut crate::provider_jobs::ProviderJobs,
    pub scope: &'scope std::thread::Scope<'scope, 'env>,
    pub theme_dialog: &'a mut Option<crate::view::ThemeDialog>,
    pub connect_dialog: &'a mut Option<crate::view::ConnectDialog>,
    pub permission_dialog: &'a mut Option<crate::view::PermissionDialog>,
    pub harness_dialog: &'a mut Option<crate::view::HarnessDialog>,
    pub tool_dialog: &'a mut Option<crate::view::ToolDialog>,
    pub tool_detail_dialog: &'a mut Option<crate::view::ToolDetailDialog>,
    pub onboarding: &'a mut Option<crate::onboarding::Onboarding>,
    pub logged_in: bool,
    pub preferences: &'a dyn crate::display_preferences::DisplayPreferencesBackend,
    pub reduce_motion: &'a mut bool,
    pub message_roles: &'a mut bool,
    pub hide_tools: &'a mut bool,
    pub model: &'a mut String,
    pub provider: &'a mut String,
    pub search: &'a mut Option<String>,
}

#[derive(Default)]
pub(crate) struct Ui {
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
}

impl Ui {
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
        let mut dialog =
            crate::view::SettingsDialog::with_daemon(0, daemon.client.endpoint().to_owned());
        dialog.daemon.loading = true;
        *dialogs.settings_dialog = Some(dialog);
        let _ = self.dispatch(daemon, Command::DaemonStatus);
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
        let switching = matches!(&command, Command::Select(_) | Command::Create(..));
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
        sessions: &mut Vec<SessionSummary>,
        index: &mut usize,
        cached: &mut Option<(SessionId, SessionProjection)>,
        status: &mut String,
        notice: &mut Option<String>,
        settings_dialog: &mut Option<crate::view::SettingsDialog>,
        right: &mut crate::right_panel::RightPanel,
        sidebar: &mut crate::view::SidebarState,
        context: &mut Option<crate::view::ContextDialog>,
        git_dialog: &mut Option<crate::view::GitDialog>,
        git_status: &mut Option<crate::view::GitStatusInfo>,
        provider_override: &mut String,
        model_override: &mut String,
    ) -> DrainResult {
        let mut changed = false;
        loop {
            match daemon.replies.try_recv() {
                Ok(Reply::View(update)) => {
                    changed = true;
                    let ViewUpdate {
                        sessions: list,
                        active,
                        projection,
                        approvals,
                        interrupted,
                        recovery_blocked,
                        running,
                        agent_error,
                        workspace_default,
                    } = *update;
                    self.workspace_default = workspace_default;
                    if let Some(target) = list.iter().position(|row| row.id == active) {
                        if self.active.as_ref() != Some(&active) {
                            self.active = Some(active.clone());
                            self.recovery_review = None;
                            self.confirmation = None;
                            self.revisions.clear();
                            self.git = git::Ui::default();
                            *git_dialog = None;
                            *git_status = None;
                            *context = None;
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
                        }
                        *index = target;
                        *sessions = list;
                        if let Some(projection) = projection {
                            *cached = Some((active, projection));
                        }
                        right.set_agent_control_error(agent_error);
                        self.approvals = approvals;
                        if interrupted && !self.interrupted {
                            *status = "中断结果未知；请使用 /recovery 核对历史与外部副作用".into();
                        }
                        self.interrupted = interrupted;
                        self.recovery_blocked = recovery_blocked;
                        self.running = running;
                        self.switching = false;
                    }
                }
                Ok(Reply::Status(message)) => {
                    changed = true;
                    *status = message;
                    self.switching = false;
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
                            }
                            Err(error) => dialog.daemon.error = Some(error),
                        }
                    }
                }
                Ok(Reply::DaemonRestarted(result)) => {
                    changed = true;
                    match result {
                        Ok(()) => {
                            *status = "daemon 已重启；请重新打开界面".to_owned();
                            return DrainResult {
                                exit: true,
                                changed: true,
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
                Ok(Reply::DaemonStopped(result)) => {
                    changed = true;
                    match result {
                        Ok(()) => {
                            return DrainResult {
                                exit: true,
                                changed: true,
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
                    }
                }
                Ok(Reply::GitIndicator(id, info)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) && !self.switching {
                        *git_status = info;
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
                        } else {
                            *status = "已达到打开文件数量上限".into();
                        }
                    }
                }
                Ok(Reply::Saved(id, path, contents, revision)) => {
                    changed = true;
                    if self.active.as_ref() == Some(&id) {
                        right.save_daemon_document(std::path::Path::new(&path), contents);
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
                    };
                }
                Err(mpsc::TryRecvError::Empty) => {
                    return DrainResult {
                        exit: false,
                        changed,
                    };
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return DrainResult {
                        exit: true,
                        changed: true,
                    };
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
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
        if !quit && !self.confirm_exit && !self.switching && question.is_none() {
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
        if !quit && !self.confirm_exit && !self.switching && question.is_none() {
            let hit_for_dialog = match &event {
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                    hits.hit(mouse.column, mouse.row)
                }
                _ => None,
            };
            let key_for_dialog = match &event {
                Event::Key(key) if key.kind == KeyEventKind::Press => Some(key.code),
                _ => None,
            };
            if let Some(Hit::TrafficClose) = hit_for_dialog {
                match dialogs.top_dialog {
                    Some(crate::dialogs::DialogId::Settings) => {
                        *dialogs.settings_dialog = None;
                        return;
                    }
                    Some(crate::dialogs::DialogId::Provider) => {
                        *dialogs.provider_dialog = None;
                        return;
                    }
                    Some(crate::dialogs::DialogId::AddProvider) => {
                        *dialogs.add_dialog = None;
                        return;
                    }
                    Some(crate::dialogs::DialogId::Theme) => {
                        if let Some(dialog) = dialogs.theme_dialog.take() {
                            crate::cancel_theme_dialog(&dialog);
                        }
                        return;
                    }
                    Some(crate::dialogs::DialogId::Connect) => {
                        if !crate::connect_wizard::dispatch_key(
                            dialogs.top_dialog,
                            dialogs.connect_dialog,
                            crossterm::event::KeyEvent::new(
                                crossterm::event::KeyCode::Esc,
                                crossterm::event::KeyModifiers::NONE,
                            ),
                            status,
                            Some(&daemon.client),
                        ) {
                            *dialogs.connect_dialog = None;
                        }
                        return;
                    }
                    Some(crate::dialogs::DialogId::Permission) => {
                        *dialogs.permission_dialog = None;
                        return;
                    }
                    Some(crate::dialogs::DialogId::Harness) => {
                        *dialogs.harness_dialog = None;
                        return;
                    }
                    Some(crate::dialogs::DialogId::Context) => {
                        *context = None;
                        return;
                    }
                    _ => {}
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::AddProvider)
                && let Some(dialog) = dialogs.add_dialog.as_mut()
            {
                if let Some(code) = key_for_dialog {
                    match dialogs
                        .provider_jobs
                        .handle_add_key(dialog, code, dialogs.scope)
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
                                let _ = self.dispatch(
                                    daemon,
                                    Command::CommitRouting {
                                        session: self.active.clone(),
                                        workspace: crate::slash_support::workspace_preference_key(
                                            workspace,
                                        ),
                                        provider,
                                        model,
                                    },
                                );
                            }
                        }
                    }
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
                                let _ = self.dispatch(
                                    daemon,
                                    Command::CommitRouting {
                                        session: self.active.clone(),
                                        workspace: crate::slash_support::workspace_preference_key(
                                            workspace,
                                        ),
                                        provider,
                                        model,
                                    },
                                );
                            }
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
                if let Some(code) = key_for_dialog {
                    match crate::provider_dialog::key_action(dialog, code) {
                        crate::provider_dialog::KeyAction::Stay => {}
                        crate::provider_dialog::KeyAction::Close => {
                            *dialogs.provider_dialog = None;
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
                                *status = format!("已切换为 {provider_id} / {model_id}");
                                let _ = self.dispatch(
                                    daemon,
                                    Command::CommitRouting {
                                        session: self.active.clone(),
                                        workspace: crate::slash_support::workspace_preference_key(
                                            workspace,
                                        ),
                                        provider: provider_id,
                                        model: model_id,
                                    },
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
                        crate::provider_dialog::KeyAction::SetupCrew => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::AddProvider);
                            *dialogs.add_dialog =
                                Some(crate::add_provider::open_crewrouter_setup_dialog());
                        }
                        crate::provider_dialog::KeyAction::Login => {
                            dialogs
                                .dialog_stack
                                .activate(crate::dialogs::DialogId::Onboarding);
                            *dialogs.onboarding = Some(crate::onboarding::Onboarding::new(true));
                        }
                        crate::provider_dialog::KeyAction::Confirm => {
                            if dialog.is_crewrouter() {
                                if let Some(confirmation) = dialog.confirmation.take() {
                                    let model_id = confirmation.model_id;
                                    *dialogs.provider_dialog = None;
                                    if let Some(id) = self.active.clone() {
                                        *status = "正在更新 CrewRouter 模型路由…".to_owned();
                                        if let Err(error) = self.dispatch(
                                            daemon,
                                            Command::CrewRoute(
                                                id,
                                                model_id,
                                                crate::slash_support::workspace_preference_key(
                                                    workspace,
                                                ),
                                            ),
                                        ) {
                                            *status =
                                                format!("无法提交 CrewRouter 路由切换：{error}");
                                        }
                                    } else {
                                        *dialogs.provider = "crewrouter".to_owned();
                                        *dialogs.model = model_id.clone();
                                        *status = "已切换为 CrewRouter".to_owned();
                                        let _ = self.dispatch(
                                            daemon,
                                            Command::CommitRouting {
                                                session: None,
                                                workspace:
                                                    crate::slash_support::workspace_preference_key(
                                                        workspace,
                                                    ),
                                                provider: "crewrouter".to_owned(),
                                                model: model_id,
                                            },
                                        );
                                    }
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
                                *status = format!("已切换为 {provider_id} / {model_id}");
                                let _ = self.dispatch(
                                    daemon,
                                    Command::CommitRouting {
                                        session: self.active.clone(),
                                        workspace: crate::slash_support::workspace_preference_key(
                                            workspace,
                                        ),
                                        provider: provider_id,
                                        model: model_id,
                                    },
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
                                .activate(crate::dialogs::DialogId::AddProvider);
                            *dialogs.add_dialog =
                                Some(crate::add_provider::open_crewrouter_setup_dialog());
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
                            *status = "CrewRouter 模型已选中，请确认更新队列".to_owned();
                        }
                        Some(crate::provider_dialog::PointerAction::ConfirmCrew) => {
                            let Some(confirmation) = dialog.confirmation.take() else {
                                return;
                            };
                            let model_id = confirmation.model_id;
                            *dialogs.provider_dialog = None;
                            if let Some(id) = self.active.clone() {
                                *status = "正在更新 CrewRouter 模型路由…".to_owned();
                                if let Err(error) = self.dispatch(
                                    daemon,
                                    Command::CrewRoute(
                                        id,
                                        model_id,
                                        crate::slash_support::workspace_preference_key(workspace),
                                    ),
                                ) {
                                    *status = format!("无法提交 CrewRouter 路由切换：{error}");
                                }
                            } else {
                                *dialogs.provider = "crewrouter".to_owned();
                                *dialogs.model = model_id.clone();
                                *status = "已切换为 CrewRouter".to_owned();
                                let _ = self.dispatch(
                                    daemon,
                                    Command::CommitRouting {
                                        session: None,
                                        workspace: crate::slash_support::workspace_preference_key(
                                            workspace,
                                        ),
                                        provider: "crewrouter".to_owned(),
                                        model: model_id,
                                    },
                                );
                            }
                        }
                        Some(crate::provider_dialog::PointerAction::CancelCrew) => {
                            dialog.confirmation = None;
                            *status = "已取消 CrewRouter 路由变更".to_owned();
                        }
                        Some(crate::provider_dialog::PointerAction::CommitModel) => {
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
                                *status = format!("已切换为 {provider_id} / {model_id}");
                                let _ = self.dispatch(
                                    daemon,
                                    Command::CommitRouting {
                                        session: self.active.clone(),
                                        workspace: crate::slash_support::workspace_preference_key(
                                            workspace,
                                        ),
                                        provider: provider_id,
                                        model: model_id,
                                    },
                                );
                            }
                        }
                        Some(crate::provider_dialog::PointerAction::Stay) | None => {}
                    }
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Settings)
                && dialogs.settings_dialog.is_some()
            {
                let values = crate::settings::Values {
                    reduce_motion: dialogs.reduce_motion,
                    message_roles: dialogs.message_roles,
                    permission,
                    hide_tools: dialogs.hide_tools,
                    model: dialogs.model,
                    provider: dialogs.provider,
                };
                if let Some(code) = key_for_dialog
                    && let Some(action) = crate::settings::InputAction::key(code)
                {
                    let mut daemon_action = None;
                    let was_focus = crate::settings::focus_mode();
                    crate::settings::dispatch_input_with(
                        action,
                        dialogs.top_dialog,
                        dialogs.settings_dialog,
                        dialogs.dialog_stack,
                        dialogs.onboarding,
                        dialogs.preferences,
                        values,
                        status,
                        &mut daemon_action,
                    );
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
                        dialogs.preferences,
                        values,
                        status,
                        &mut daemon_action,
                    )
                {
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
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Theme)
                && dialogs.theme_dialog.is_some()
            {
                if let Some(code) = key_for_dialog
                    && crate::theme_dialog::dispatch_key(
                        dialogs.top_dialog,
                        code,
                        dialogs.theme_dialog,
                        status,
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
                if let Some(code) = key_for_dialog
                    && crate::connect_wizard::dispatch_key(
                        dialogs.top_dialog,
                        dialogs.connect_dialog,
                        crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE),
                        status,
                        Some(&daemon.client),
                    )
                {
                    return;
                }
                if crate::connect_wizard::dispatch_pointer(
                    dialogs.top_dialog,
                    dialogs.connect_dialog,
                    hit_for_dialog.as_ref(),
                    status,
                    Some(&daemon.client),
                ) {
                    return;
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Permission)
                && let Some(dialog) = dialogs.permission_dialog.as_mut()
            {
                use crate::view::PermissionAction;
                let action = match (key_for_dialog, hit_for_dialog.as_ref()) {
                    (Some(code), _) => dialog.key(code),
                    (_, Some(Hit::PermissionRow(row))) => dialog.select(*row),
                    _ => PermissionAction::None,
                };
                match action {
                    PermissionAction::None => {}
                    PermissionAction::Close => *dialogs.permission_dialog = None,
                    PermissionAction::Apply(mode) => {
                        *permission = mode;
                        *dialogs.permission_dialog = None;
                        *status = crate::i18n::permission_changed(mode);
                    }
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Harness)
                && let Some(dialog) = dialogs.harness_dialog.as_mut()
            {
                let selected_kind = match (key_for_dialog, hit_for_dialog.as_ref()) {
                    (Some(KeyCode::Esc), _) => {
                        *dialogs.harness_dialog = None;
                        return;
                    }
                    (Some(code), _) => dialog.key(code),
                    (_, Some(Hit::HarnessRow(row))) => dialog.select(*row),
                    _ => None,
                };
                if let Some(kind) = selected_kind {
                    *dialogs.harness_dialog = None;
                    if let Some(id) = self.active.clone()
                        && let Err(error) = self.dispatch(daemon, Command::Harness(id, kind))
                    {
                        *status = error;
                    }
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
            if dialogs.top_dialog == Some(crate::dialogs::DialogId::Onboarding)
                && let Some(guide) = dialogs.onboarding.as_mut()
            {
                if let Some(code) = key_for_dialog
                    && matches!(code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q'))
                {
                    let _ = guide;
                    *dialogs.onboarding = None;
                    return;
                }
                if key_for_dialog.is_some() || hit_for_dialog.is_some() {
                    return;
                }
            }
        }
        if !quit
            && !self.confirm_exit
            && !self.switching
            && question.is_none()
            && git_dialog.is_some()
        {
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
            && !self.switching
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
            let save_key = matches!(&event, Event::Key(key) if right.editor_focus && key.kind == KeyEventKind::Press && key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL));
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
            if right.editor_focus && right.daemon_editor_event(&event) {
                if !right.editor_focus {
                    sidebar.set_drawer(MobileDrawer::None);
                    *status = "已返回会话".into();
                }
                return;
            }
            if right.daemon_panel_event(&event, Some(&daemon.client)) {
                return;
            }
        }
        let hit = match &event {
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                hits.hit(mouse.column, mouse.row)
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollUp => {
                *scroll = scroll.saturating_add(3);
                return;
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollDown => {
                *scroll = scroll.saturating_sub(3);
                return;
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
        let id = self.active.clone();
        let code = key.map(|key| key.code);
        let open_picker = || {
            crate::session_picker::SessionPicker::new(
                sessions,
                id.as_ref(),
                coordinator.next_generation(),
            )
        };
        let ctrl_c = key.is_some_and(|key| {
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
        });
        let cmd = if ctrl_c {
            match ctrl_c_action(self.running, self.switching, input.is_empty()) {
                InterruptAction::CancelRun => id.clone().map(Command::Cancel),
                InterruptAction::ClearInput => {
                    input.clear();
                    None
                }
                InterruptAction::Exit => Some(Command::Exit("continue")),
            }
        } else if quit || matches!(hit, Some(Hit::Hint(HintAction::Quit))) {
            if self.running || self.switching {
                self.confirm_exit = true;
                self.confirm_exit_selected = 1;
                None
            } else {
                Some(Command::Exit("continue"))
            }
        } else if self.switching {
            return;
        } else if let (Some(form), Some(id)) = (question.as_mut(), id.as_ref()) {
            use crate::question::QuestionAction;
            let action = match hit {
                Some(Hit::QuestionOption(q, option)) => {
                    form.click_option(q, option);
                    QuestionAction::None
                }
                Some(Hit::QuestionTab(tab)) => {
                    form.click_tab(tab);
                    QuestionAction::None
                }
                _ => match &event {
                    Event::Paste(text) => {
                        form.paste(text);
                        QuestionAction::None
                    }
                    _ => code.map_or(QuestionAction::None, |code| form.on_key(code, workspace)),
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
                selected.map(Command::Select)
            } else {
                None
            }
        } else if let Some(open) = menu.as_mut() {
            let selected = match (code, hit) {
                (Some(KeyCode::Enter), _) => Some(open.selected),
                (_, Some(Hit::ModeRow(row))) => Some(row),
                (Some(KeyCode::Esc), _) => {
                    *menu = None;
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
            if let Some(row) = selected {
                *menu = None;
                id.clone()
                    .zip(MODE_OPTIONS.get(row))
                    .map(|(id, option)| Command::Mode(id, option.mode))
            } else {
                None
            }
        } else {
            match (code, hit) {
                (_, Some(Hit::SidebarSession(row))) => {
                    sessions.get(row).map(|row| Command::Select(row.id.clone()))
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
                    self.open_settings(daemon, &mut dialogs);
                    None
                }
                (_, Some(Hit::ToggleApprove)) => {
                    dialogs
                        .dialog_stack
                        .activate(crate::dialogs::DialogId::Permission);
                    *dialogs.permission_dialog =
                        Some(crate::view::PermissionDialog::new(*permission));
                    None
                }
                (_, Some(Hit::ProviderTarget)) => {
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
                        Some(Command::Create(id.clone(), Mode::Code))
                    }
                }
                (_, Some(Hit::ContextUsage)) => {
                    let (w, h) = crossterm::terminal::size().unwrap_or((124, 24));
                    right.toggle_info_in(sidebar, w, h);
                    None
                }
                (_, Some(Hit::Mode)) => {
                    *menu = Some(mode_menu(projection));
                    None
                }
                (_, Some(Hit::Allow | Hit::Deny)) => {
                    id.clone()
                        .zip(self.approvals.first())
                        .map(|(id, approval)| {
                            Command::Approval(
                                id,
                                approval.id.to_string(),
                                matches!(hits_for_event(hits, &event), Some(Hit::Allow)),
                            )
                        })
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
                (Some(KeyCode::Esc), _) => {
                    *notice = None;
                    sidebar.set_drawer(MobileDrawer::None);
                    None
                }
                (Some(KeyCode::Enter), _) if input.starts_with('/') => {
                    let mut command = input.clone();
                    if crate::slash::is_open(&command) {
                        let hits = crate::slash::matches_in_daemon(&command);
                        match crate::slash::submit(input, &hits, &mut *slash_selected) {
                            crate::slash::SubmitAction::Execute(prepared) => command = prepared,
                            crate::slash::SubmitAction::ContinueAfterCompletion => return,
                            crate::slash::SubmitAction::Ignore => command.clear(),
                        }
                    } else {
                        input.clear();
                    }
                    let (raw, args) = crate::split_slash(&command);
                    let name = daemon_slash_name(raw);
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
                            self.open_settings(daemon, &mut dialogs);
                            None
                        }
                        "settings" => {
                            match crate::settings::apply_settings(
                                dialogs.preferences,
                                dialogs.reduce_motion,
                                dialogs.message_roles,
                                args,
                                permission,
                                dialogs.hide_tools,
                                dialogs.model,
                                dialogs.provider,
                            ) {
                                crate::SlashOutcome::Status(msg) => *status = msg,
                                crate::SlashOutcome::Panel { body, .. } => *notice = Some(body),
                                _ => {}
                            }
                            let provider = dialogs.provider.trim().to_owned();
                            let model = dialogs.model.trim().to_owned();
                            if provider.is_empty() || model.is_empty() {
                                None
                            } else {
                                Some(Command::CommitRouting {
                                    session: self.active.clone(),
                                    workspace: crate::slash_support::workspace_preference_key(
                                        workspace,
                                    ),
                                    provider,
                                    model,
                                })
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
                                    Some(pref) => *status = crate::apply_theme_pref(pref),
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
                        "permissions" => {
                            if args.is_empty() {
                                dialogs
                                    .dialog_stack
                                    .activate(crate::dialogs::DialogId::Permission);
                                *dialogs.permission_dialog =
                                    Some(crate::view::PermissionDialog::new(*permission));
                            } else if let Some(mode) = blora_policy::PermissionMode::parse(args) {
                                *permission = mode;
                                *status = crate::i18n::permission_changed(mode);
                            } else {
                                *status =
                                    "可用权限模式：default、acceptEdits、plan、bypassPermissions"
                                        .into();
                            }
                            None
                        }
                        "yes" => {
                            if yes_enables(args, permission.auto_approve()) {
                                dialogs
                                    .dialog_stack
                                    .activate(crate::dialogs::DialogId::Permission);
                                *dialogs.permission_dialog =
                                    Some(crate::view::PermissionDialog::bypass_warning());
                            } else {
                                *permission = blora_policy::PermissionMode::Ask;
                                *status = crate::i18n::permission_changed(*permission);
                            }
                            None
                        }
                        "no" => {
                            *permission = blora_policy::PermissionMode::Ask;
                            *status = crate::i18n::permission_changed(*permission);
                            None
                        }
                        // Canonical names only; aliases are folded by daemon_slash_name.
                        "cancel" => id.clone().map(Command::Cancel),
                        "steer" if !args.is_empty() => {
                            id.clone().map(|id| Command::Steer(id, args.to_owned()))
                        }
                        "steer" => {
                            *status = "用法：/steer <消息>".into();
                            None
                        }
                        "task" if !args.is_empty() => {
                            task_command(id.clone(), args, 0, None, permission.auto_approve())
                        }
                        "task" => {
                            *status = "用法：/task <提示词>".into();
                            None
                        }
                        "cron" => match parse_cron_args(args) {
                            Some((expr, prompt)) => match cron_delay_seconds(&expr) {
                                Some(delay) => task_command(
                                    id.clone(),
                                    &prompt,
                                    delay,
                                    Some(expr),
                                    permission.auto_approve(),
                                ),
                                None => {
                                    *status = format!("无效 cron 表达式：{expr}");
                                    None
                                }
                            },
                            None => {
                                *status = "用法：/cron <分 时 日 月 周> <提示词>".into();
                                None
                            }
                        },
                        "loop" => match parse_loop_args(args) {
                            Some((delay, prompt)) => task_command(
                                id.clone(),
                                &prompt,
                                delay,
                                None,
                                permission.auto_approve(),
                            ),
                            None => {
                                *status = "用法：/loop <30s|5m|1h|2d> <提示词>".into();
                                None
                            }
                        },
                        "pump" => Some(Command::PumpTasks),
                        "diff" => id
                            .clone()
                            .map(|id| Command::Query(id, "git".to_owned(), "diff".to_owned())),
                        "log" => id
                            .clone()
                            .map(|id| Command::Query(id, "git".to_owned(), "log".to_owned())),
                        "read" if !args.is_empty() => id
                            .clone()
                            .map(|id| Command::Query(id, "open".to_owned(), args.to_owned())),
                        "read" => {
                            *status = "用法：/read <路径>".into();
                            None
                        }
                        "status" => {
                            *status = match projection.and_then(|p| p.session.as_ref()) {
                                Some(session) => format!(
                                    "{}  {}  {}",
                                    session.id,
                                    session.mode.as_str(),
                                    session.status.as_str()
                                ),
                                None => match id.as_ref() {
                                    Some(id) => id.to_string(),
                                    None => "无会话".to_owned(),
                                },
                            };
                            None
                        }
                        "id" => {
                            *status = id
                                .as_ref()
                                .map_or_else(|| "无会话".to_owned(), ToString::to_string);
                            None
                        }
                        "pwd" => {
                            *status = projection
                                .and_then(|p| p.session.as_ref())
                                .map(|session| session.workspace_path.clone())
                                .unwrap_or_else(|| "无会话".to_owned());
                            None
                        }
                        "copy" => {
                            *status = match projection.and_then(last_assistant_text) {
                                Some(text) => crate::clipboard::copy_text_to_clipboard(&text),
                                None => "没有可复制的回复".to_owned(),
                            };
                            None
                        }
                        "goto" if !args.is_empty() => {
                            let needle = args.to_ascii_lowercase();
                            match sessions.iter().find(|session| {
                                session.id.as_str().to_ascii_lowercase().contains(&needle)
                                    || session
                                        .title
                                        .as_deref()
                                        .unwrap_or("")
                                        .to_ascii_lowercase()
                                        .contains(&needle)
                            }) {
                                Some(session) => Some(Command::Select(session.id.clone())),
                                None => {
                                    *status = format!("没有匹配 {args} 的会话");
                                    None
                                }
                            }
                        }
                        "goto" => {
                            *status = "用法：/goto <id|标题>".into();
                            None
                        }
                        "next" | "prev" => match id.as_ref().and_then(|current| {
                            sessions.iter().position(|session| &session.id == current)
                        }) {
                            Some(position) if sessions.len() > 1 => {
                                let target = if name == "next" {
                                    (position + 1) % sessions.len()
                                } else {
                                    (position + sessions.len() - 1) % sessions.len()
                                };
                                sessions
                                    .get(target)
                                    .map(|session| Command::Select(session.id.clone()))
                            }
                            Some(_) => {
                                *status = "没有其他会话".into();
                                None
                            }
                            None => {
                                *status = "当前会话不在列表中".into();
                                None
                            }
                        },
                        "reload" => Some(Command::Refresh),
                        "approvals" => {
                            *notice = Some(if self.approvals.is_empty() {
                                "没有待处理审批".to_owned()
                            } else {
                                self.approvals
                                    .iter()
                                    .map(|row| format!("{}  {}", row.id, row.summary))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            });
                            None
                        }
                        "steer-agent" => match split_agent_message(args) {
                            Some((agent, message)) => {
                                Some(Command::AgentSteer(agent.to_owned(), message.to_owned()))
                            }
                            None => {
                                *status = "用法：/steer-agent <id> <消息>".into();
                                None
                            }
                        },
                        "cancel-agent" => match single_agent_id(args) {
                            Some(agent) => Some(Command::AgentCancel(agent.to_owned())),
                            None => {
                                *status = "用法：/cancel-agent <id>".into();
                                None
                            }
                        },
                        "resume-agent" => match split_agent_message(args) {
                            Some((agent, prompt)) => {
                                Some(Command::AgentResume(agent.to_owned(), prompt.to_owned()))
                            }
                            None => {
                                *status = "用法：/resume-agent <id> <提示词>".into();
                                None
                            }
                        },
                        "code" => Some(Command::Create(id.clone(), Mode::Code)),
                        "work" => Some(Command::Create(id.clone(), Mode::Work)),
                        "agent" => Some(Command::Create(id.clone(), Mode::Agent)),
                        "imagine" => Some(Command::Create(id.clone(), Mode::Imagine)),
                        "compact" => id.clone().map(Command::Compact),
                        "checkpoint" => id.clone().map(Command::Checkpoint),
                        "plan" => {
                            *permission = if *permission == blora_policy::PermissionMode::Plan {
                                blora_policy::PermissionMode::Ask
                            } else {
                                blora_policy::PermissionMode::Plan
                            };
                            *status = crate::i18n::permission_changed(*permission);
                            None
                        }
                        "tools" => {
                            *dialogs.hide_tools = !*dialogs.hide_tools;
                            *status = if *dialogs.hide_tools {
                                "已隐藏工具调用".into()
                            } else {
                                "已显示工具调用".into()
                            };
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
                            *notice = Some(crate::slash::help_text_in_daemon(args));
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
                                    Some(Command::CommitRouting {
                                        session: self.active.clone(),
                                        workspace: crate::slash_support::workspace_preference_key(
                                            workspace,
                                        ),
                                        provider,
                                        model,
                                    })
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
                        "new" => Some(Command::Create(id.clone(), Mode::Code)),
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
                            .map(|id| Command::Query(id, name.to_owned(), args.to_owned())),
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
                                id,
                                input.clone(),
                                *permission,
                                dialogs.provider.clone(),
                                dialogs.model.clone(),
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
                    if let Event::Paste(text) = &event {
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
                    *scroll = 0;
                    *notice = None;
                }
                Ok(()) => {}
                Err(error) => *status = error,
            }
        }
    }
}

fn hits_for_event(
    hits: &crate::view::HitMap,
    event: &crossterm::event::Event,
) -> Option<crate::view::Hit> {
    if let crossterm::event::Event::Mouse(mouse) = event {
        hits.hit(mouse.column, mouse.row)
    } else {
        None
    }
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// The daemon TUI dispatches slash commands by literal name against a subset
/// of the catalog, so catalog aliases are folded to canonical names here.
fn daemon_slash_name(name: &str) -> &str {
    let canonical = crate::slash::resolve(name).map_or(name, |spec| spec.name);
    match canonical {
        "permission" => "permissions",
        "pause" => "task-pause",
        "unpause" => "task-resume",
        "cancel-task" => "task-cancel",
        _ => canonical,
    }
}

fn last_assistant_text(projection: &SessionProjection) -> Option<String> {
    projection
        .transcript
        .iter()
        .rev()
        .find_map(|item| match item {
            blora_session::TranscriptItem::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        })
}

fn task_command(
    id: Option<SessionId>,
    prompt: &str,
    delay_seconds: u64,
    cron: Option<String>,
    auto_approve: bool,
) -> Option<Command> {
    id.map(|id| Command::CreateTask {
        id,
        title: prompt.chars().take(40).collect(),
        prompt: prompt.to_owned(),
        delay_seconds,
        cron,
        auto_approve,
    })
}

fn parse_cron_args(args: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = args.split_whitespace().collect();
    if parts.len() < 6 {
        return None;
    }
    Some((parts[..5].join(" "), parts[5..].join(" ")))
}

fn parse_loop_args(args: &str) -> Option<(u64, String)> {
    let (spec, prompt) = args.split_once(char::is_whitespace)?;
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return None;
    }
    Some((parse_delay_seconds(spec)?, prompt.to_owned()))
}

fn parse_delay_seconds(spec: &str) -> Option<u64> {
    let spec = spec.trim();
    let split = spec.len().checked_sub(1)?;
    let (digits, unit) = spec.split_at(split);
    let value: u64 = digits.parse().ok()?;
    if value == 0 {
        return None;
    }
    let factor = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return None,
    };
    value.checked_mul(factor)
}

fn cron_delay_seconds(expr: &str) -> Option<u64> {
    let now = chrono::Utc::now();
    let next = blora_runtime::next_cron(expr, now).ok()?;
    (next - now).num_seconds().try_into().ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterruptAction {
    CancelRun,
    ClearInput,
    Exit,
}

fn ctrl_c_action(running: bool, switching: bool, input_empty: bool) -> InterruptAction {
    if running || switching {
        InterruptAction::CancelRun
    } else if !input_empty {
        InterruptAction::ClearInput
    } else {
        InterruptAction::Exit
    }
}

/// `/yes` only requests bypass; the warning dialog performs the confirmation.
fn yes_enables(args: &str, auto_approve: bool) -> bool {
    match args {
        "off" | "false" | "0" | "no" => false,
        "on" | "true" | "1" => true,
        _ => !auto_approve,
    }
}

fn split_agent_message(args: &str) -> Option<(&str, &str)> {
    let (agent, message) = args.trim().split_once(char::is_whitespace)?;
    let message = message.trim();
    (!agent.is_empty() && !message.is_empty()).then_some((agent, message))
}

fn single_agent_id(args: &str) -> Option<&str> {
    let args = args.trim();
    (!args.is_empty() && args.split_whitespace().count() == 1).then_some(args)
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
            .arg("127.0.0.1:0")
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
            detail.as_ref().map(|dialog| dialog.tool.name.as_str()),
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
}

#[cfg(test)]
mod slash_name_tests {
    use super::*;

    #[test]
    fn catalog_aliases_fold_to_daemon_canonical_names() {
        for (alias, canonical) in [
            ("stop", "cancel"),
            ("?", "help"),
            ("keys", "keymap"),
            ("shortcuts", "keymap"),
            ("appearance", "theme"),
            ("ls-sessions", "sessions"),
            ("find-transcript", "search"),
            ("grep", "find"),
            ("thinking", "reasoning"),
            ("yolo", "yes"),
            ("always-approve", "yes"),
            ("auto", "yes"),
            ("m", "model"),
            ("events", "timeline"),
            ("mem", "memory"),
            ("plugin", "plugins"),
            ("ls", "files"),
            ("q", "quit"),
            ("permission", "permissions"),
            ("permissions", "permissions"),
            ("steer-subagent", "steer-agent"),
            ("stop-agent", "cancel-agent"),
            ("resume-subagent", "resume-agent"),
        ] {
            assert_eq!(daemon_slash_name(alias), canonical, "alias {alias}");
        }
        assert_eq!(daemon_slash_name("STOP"), "cancel");
    }

    #[test]
    fn task_names_fold_to_existing_worker_query_names() {
        assert_eq!(daemon_slash_name("pause"), "task-pause");
        assert_eq!(daemon_slash_name("unpause"), "task-resume");
        assert_eq!(daemon_slash_name("resume-task"), "task-resume");
        assert_eq!(daemon_slash_name("cancel-task"), "task-cancel");
    }

    #[test]
    fn open_and_switch_fold_to_goto_like_the_catalog() {
        assert_eq!(daemon_slash_name("open"), "goto");
        assert_eq!(daemon_slash_name("switch"), "goto");
    }

    #[test]
    fn cron_arguments_split_expression_and_prompt() {
        assert_eq!(
            parse_cron_args("0 * * * * run the checks"),
            Some(("0 * * * *".to_owned(), "run the checks".to_owned()))
        );
        assert_eq!(parse_cron_args("0 * * *"), None);
    }

    #[test]
    fn loop_arguments_parse_supported_durations() {
        assert_eq!(
            parse_loop_args("30s check the inbox"),
            Some((30, "check the inbox".to_owned()))
        );
        assert_eq!(parse_loop_args("5m  ping"), Some((300, "ping".to_owned())));
        assert_eq!(
            parse_loop_args("2d cleanup"),
            Some((172_800, "cleanup".to_owned()))
        );
        assert_eq!(parse_loop_args("10x nope"), None);
        assert_eq!(parse_loop_args("30s"), None);
        assert_eq!(parse_delay_seconds("0s"), None);
    }

    #[test]
    fn task_command_truncates_title_and_requires_a_session() {
        let command = task_command(Some(SessionId::generate()), &"x".repeat(50), 0, None, false);
        assert!(matches!(
            command,
            Some(Command::CreateTask { title, .. }) if title.chars().count() == 40
        ));
        assert!(task_command(None, "prompt", 0, None, false).is_none());
    }

    #[test]
    fn ctrl_c_prefers_cancel_then_draft_clear_then_exit() {
        assert_eq!(ctrl_c_action(true, false, true), InterruptAction::CancelRun);
        assert_eq!(
            ctrl_c_action(false, true, false),
            InterruptAction::CancelRun
        );
        assert_eq!(
            ctrl_c_action(false, false, false),
            InterruptAction::ClearInput
        );
        assert_eq!(ctrl_c_action(false, false, true), InterruptAction::Exit);
    }

    #[test]
    fn yes_toggle_matches_catalog_semantics() {
        assert!(yes_enables("on", false));
        assert!(yes_enables("", false));
        assert!(!yes_enables("off", false));
        assert!(!yes_enables("", true));
    }

    #[test]
    fn agent_arguments_split_id_and_payload() {
        assert_eq!(
            split_agent_message("agt_1 do the thing"),
            Some(("agt_1", "do the thing"))
        );
        assert_eq!(split_agent_message("agt_1"), None);
        assert_eq!(split_agent_message("   "), None);
        assert_eq!(single_agent_id("agt_1"), Some("agt_1"));
        assert_eq!(single_agent_id("agt_1 extra"), None);
        assert_eq!(single_agent_id("   "), None);
    }
}
