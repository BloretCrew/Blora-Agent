// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Side panel tools backed by the daemon instead of a local runtime.

use super::*;
use crate::daemon_client::{DaemonClient, EventStreamMessage};
use crate::event_pump::WakeSender;
use blora_session::SessionProjection;
use std::time::Duration;

const DAEMON_CHAT_SSE_POLL: Duration = Duration::from_secs(10);
const DAEMON_CHAT_RUNNING_FALLBACK: Duration = Duration::from_millis(250);

pub(crate) struct DaemonChatResult {
    generation: u64,
    session_id: SessionId,
    /// Full projection used only to recover from a missing/invalid baseline.
    projection: Option<SessionProjection>,
    /// Sequence of the projection the incremental events apply to.
    projection_base: Option<u64>,
    projection_events: Vec<blora_events::EventEnvelope>,
    /// Whether this result fetched and synchronized the session projection.
    /// A run-status-only poll leaves projection state untouched.
    projection_synced: bool,
    snapshot: Option<crate::daemon_client::SessionSnapshot>,
    request_id: Option<String>,
    run_status: Option<crate::daemon_client::RunRequestStatus>,
    run_status_not_found: bool,
    run_status_error: Option<String>,
    fatal_error: Option<String>,
    /// `show_session` failed. Preserve the previous projection/status, but
    /// still apply a completed run status when one was returned.
    snapshot_error: Option<String>,
    /// `show_session` succeeded, but canonical projection advancement failed.
    /// Keep syncing run status instead of treating this as a fatal run error.
    projection_error: Option<String>,
    waiting_approval: bool,
    finished_status: Option<String>,
}

impl RightPanel {
    pub(crate) fn open_daemon_terminal(&mut self, workspace: &Path) {
        self.collapsed = false;
        if !self.tabs.contains(&Tab::Terminal) {
            self.tabs.push(Tab::Terminal);
            self.terminal_workspace = workspace.to_path_buf();
            match crate::right_terminal::TerminalPane::spawn_with_wake(
                workspace,
                34,
                13,
                self.daemon_chat_wake.clone(),
            ) {
                Ok(pane) => self.terminal = Some(pane),
                Err(error) => self.terminal_error = error,
            }
        }
        if self.active != Tab::Terminal {
            self.transitions
                .start_page(self.reduce_motion, std::time::Instant::now());
        }
        self.active = Tab::Terminal;
        self.focused = true;
    }

    pub(crate) fn open_daemon_chat_async_placeholder(&mut self) {
        self.collapsed = false;
        if !self.tabs.contains(&Tab::Chat) {
            self.tabs.push(Tab::Chat);
        }
        self.active = Tab::Chat;
        self.focused = true;
        self.chat_error.clear();
        self.chat_open_requested = true;
        if self.chat.is_none() {
            self.transitions
                .start_page(self.reduce_motion, std::time::Instant::now());
        }
    }

    pub(crate) fn take_daemon_chat_open_request(&mut self) -> bool {
        std::mem::take(&mut self.chat_open_requested)
    }

    pub(crate) fn finish_daemon_chat_created(&mut self, id: SessionId, workspace: &Path) {
        self.chat = Some(SideChat::new(id, workspace));
        self.chat_projection_dirty = true;
        self.chat_error.clear();
        self.daemon_chat_request = None;
        self.daemon_chat_synced = None;
        self.daemon_chat_stream = None;
        self.daemon_chat_dirty_sequence = 0;
        self.daemon_chat_force_full = true;
        self.daemon_chat_generation = self.daemon_chat_generation.wrapping_add(1);
        self.daemon_chat_job = None;
        self.activate_daemon_chat();
    }

    pub(crate) fn chat_open_pending(&self) -> bool {
        self.chat_open_requested
    }

    pub(crate) fn open_daemon_chat(
        &mut self,
        client: &DaemonClient,
        workspace: &Path,
    ) -> Result<(), String> {
        self.collapsed = false;
        if self.chat.is_some() {
            self.activate_daemon_chat();
            return Ok(());
        }
        let workspace_path = workspace.display().to_string();
        let created = client
            .create_side_session(&workspace_path)
            .map_err(|error| format!("无法创建侧聊会话：{error}"))?;
        let id = created
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "daemon 未返回侧聊会话 ID".to_owned())
            .and_then(|id| SessionId::parse(id).map_err(|error| error.to_string()))?;
        if !self.tabs.contains(&Tab::Chat) {
            self.tabs.push(Tab::Chat);
        }
        self.chat = Some(SideChat::new(id, workspace));
        self.chat_projection_dirty = true;
        self.chat_error.clear();
        self.daemon_chat_request = None;
        self.daemon_chat_synced = None;
        self.daemon_chat_stream = None;
        self.daemon_chat_dirty_sequence = 0;
        self.daemon_chat_force_full = true;
        self.daemon_chat_generation = self.daemon_chat_generation.wrapping_add(1);
        self.daemon_chat_job = None;
        self.activate_daemon_chat();
        Ok(())
    }

    fn activate_daemon_chat(&mut self) {
        if self.active != Tab::Chat {
            self.transitions
                .start_page(self.reduce_motion, std::time::Instant::now());
        }
        self.chat_error.clear();
        self.active = Tab::Chat;
        self.focused = true;
    }

    pub(crate) fn set_daemon_chat_error(&mut self, error: String) {
        self.collapsed = false;
        if !self.tabs.contains(&Tab::Chat) {
            self.tabs.push(Tab::Chat);
        }
        if self.active != Tab::Chat {
            self.transitions
                .start_page(self.reduce_motion, std::time::Instant::now());
        }
        self.chat = None;
        self.daemon_chat_stream = None;
        self.daemon_chat_dirty_sequence = 0;
        self.daemon_chat_force_full = false;
        self.chat_projection_dirty = false;
        self.daemon_chat_generation = self.daemon_chat_generation.wrapping_add(1);
        self.daemon_chat_job = None;
        self.chat_error = error;
        self.active = Tab::Chat;
        self.focused = true;
    }

    pub(crate) fn daemon_mouse_action(
        &mut self,
        column: u16,
        row: u16,
        client: &DaemonClient,
        workspace: &Path,
    ) -> bool {
        if self.video_fullscreen() {
            return self.handle_video_fullscreen_click(column, row);
        }
        match self.hit_action_at(column, row) {
            Some(Action::Tab(Tab::Terminal)) => {
                self.open_daemon_terminal(workspace);
                true
            }
            Some(Action::Tab(Tab::Chat)) => {
                self.open_daemon_chat_async_placeholder();
                true
            }
            Some(Action::Tab(Tab::Info)) if self.active != Tab::Files => {
                self.open_info();
                self.focused = true;
                true
            }
            Some(Action::Close(tab @ (Tab::Terminal | Tab::Chat))) => {
                if tab == Tab::Chat {
                    self.cancel_daemon_chat(Some(client));
                }
                self.close(tab);
                true
            }
            Some(Action::Collapse) => {
                self.set_collapsed(true);
                true
            }
            Some(Action::Restore) => {
                self.set_collapsed(false);
                true
            }
            Some(Action::Restart) if self.active == Tab::Terminal => {
                self.restart_terminal();
                true
            }
            Some(Action::Focus) => {
                self.focused = true;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn blur_if_outside(&mut self, column: u16, row: u16) {
        if !self
            .area
            .get()
            .is_some_and(|area| area.contains((column, row).into()))
        {
            self.focused = false;
        }
    }

    pub(crate) fn daemon_panel_event(
        &mut self,
        event: &Event,
        client: Option<&DaemonClient>,
    ) -> bool {
        self.daemon_panel_event_with_main_permission(
            event,
            client,
            blora_policy::PermissionMode::Auto,
        )
    }

    pub(crate) fn daemon_panel_event_with_main_permission(
        &mut self,
        event: &Event,
        client: Option<&DaemonClient>,
        main_permission: blora_policy::PermissionMode,
    ) -> bool {
        if self.active == Tab::Files {
            if let Event::Mouse(mouse) = event
                && matches!(
                    mouse.kind,
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                )
                && self
                    .area
                    .get()
                    .is_some_and(|area| area.contains((mouse.column, mouse.row).into()))
            {
                let delta = if mouse.kind == MouseEventKind::ScrollDown {
                    3
                } else {
                    -3
                };
                return self.file_mouse_scroll_event(mouse.column, mouse.row, delta);
            }
            return false;
        }
        if let Event::Mouse(mouse) = event {
            if !self
                .area
                .get()
                .is_some_and(|area| area.contains((mouse.column, mouse.row).into()))
            {
                return false;
            }
            let delta = match mouse.kind {
                MouseEventKind::ScrollDown => 3isize,
                MouseEventKind::ScrollUp => -3isize,
                _ => return false,
            };
            match self.active {
                Tab::Info => self.info.scroll_by(delta),
                Tab::Chat => {
                    if let Some(chat) = self.chat.as_mut() {
                        chat.scroll_page(delta > 0, delta.unsigned_abs() as usize);
                    }
                }
                Tab::Terminal => self.terminal_mouse_scroll(mouse, delta),
                _ => {}
            }
            return true;
        }
        if let Event::Key(key) = event {
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                return true;
            }
            if !self.focused {
                return false;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                match key.code {
                    KeyCode::Char('g') => {
                        self.focused = false;
                        return true;
                    }
                    KeyCode::Char('w') => {
                        if self.active == Tab::Chat {
                            self.cancel_daemon_chat(client);
                        }
                        self.close(self.active);
                        return true;
                    }
                    KeyCode::Char('c') if self.active == Tab::Chat => {
                        self.cancel_daemon_chat(client);
                        return true;
                    }
                    _ => {}
                }
            }
            if key.code == KeyCode::Tab
                && (self.active != Tab::Terminal || key.modifiers.contains(KeyModifiers::CONTROL))
                && let Some(next) = self.cycle_tab()
            {
                self.active = next;
                self.focused = true;
                return true;
            }
        }
        if !self.focused || self.area.get().is_none() {
            return false;
        }
        match self.active {
            Tab::Terminal => {
                self.terminal_event(event);
                true
            }
            Tab::Chat => {
                let Some(chat) = self.chat.as_mut() else {
                    return false;
                };
                chat::handle_event(chat, event, None, client, main_permission)
            }
            _ => false,
        }
    }

    pub(crate) fn sync_daemon(
        &mut self,
        client: &DaemonClient,
        permission: blora_policy::PermissionMode,
        model: &str,
        provider: &str,
        wake: Option<&WakeSender>,
        now: std::time::Instant,
        sync_chat: bool,
    ) {
        if let Some(wake) = wake
            && self.daemon_chat_wake.is_none()
        {
            self.set_chat_wake(wake.clone());
        }
        self.files.reduce_motion = self.reduce_motion;
        if let Some(terminal) = self.terminal.as_mut() {
            if self.active == Tab::Terminal {
                terminal.poll();
                if terminal.take_changed() {
                    self.redraw_requested.set(true);
                }
                if let Some(area) = self.area.get() {
                    let _ = terminal
                        .resize(area.width.saturating_sub(1), area.height.saturating_sub(4));
                }
            }
        }
        self.drain_daemon_chat_job();
        if !sync_chat {
            return;
        }
        self.sync_daemon_chat_sse(client);
        let Some(chat) = self.chat.as_ref() else {
            return;
        };
        let interval = if self.chat_projection_dirty {
            Duration::ZERO
        } else if chat.running {
            DAEMON_CHAT_RUNNING_FALLBACK
        } else {
            DAEMON_CHAT_SSE_POLL
        };
        if self
            .daemon_chat_synced
            .is_some_and(|last| now.duration_since(last) < interval)
            || self.daemon_chat_job.is_some()
        {
            return;
        }
        if !self.chat_projection_dirty && self.daemon_chat_request.is_none() && !chat.running {
            return;
        }
        self.daemon_chat_synced = Some(now);

        let last_sequence = self
            .chat
            .as_ref()
            .map(|chat| chat.projection.last_sequence)
            .unwrap_or_default();
        let force_full = self.daemon_chat_force_full;
        let sync_projection = self.chat_projection_dirty || force_full;

        if !chat.running && !chat.queue.is_empty() {
            let effective_permission = chat.permission(permission);
            if effective_permission == blora_policy::PermissionMode::Yolo
                && !chat.is_permission_confirmed(blora_policy::PermissionMode::Yolo)
            {
                if let Some(chat) = self.chat.as_mut() {
                    chat.status = "需先显式确认侧聊全自动权限".to_owned();
                }
                return;
            }
            if let Some(request) = self.request(permission, model, provider) {
                let route = self.chat.as_ref().and_then(|chat| chat.route.clone());
                let request_id = SessionId::generate().to_string();
                let run_permission = request.options.permission.unwrap_or(permission);
                let confirmed = run_permission == blora_policy::PermissionMode::Yolo
                    && self
                        .chat
                        .as_ref()
                        .is_some_and(|chat| chat.is_permission_confirmed(run_permission));
                let generation = self.daemon_chat_generation;
                let chat_id = request.id.clone();
                let run_provider = provider.to_owned();
                let run_model = model.to_owned();
                let client = client.clone();
                let wake = self.daemon_chat_wake.clone();
                let (tx, rx) = mpsc::channel();
                self.daemon_chat_request = Some(request_id.clone());
                self.daemon_chat_job = Some(rx);
                thread::spawn(move || {
                    let result = run_daemon_chat_request(
                        &client,
                        generation,
                        chat_id,
                        route,
                        request,
                        request_id,
                        run_permission,
                        confirmed,
                        last_sequence,
                        &run_provider,
                        &run_model,
                    );
                    let _ = tx.send(result);
                    if let Some(wake) = wake {
                        wake.notify();
                    }
                });
                return;
            }
        }

        if let Some(request_id) = self.daemon_chat_request.clone() {
            let Some(chat) = self.chat.as_ref() else {
                return;
            };
            let generation = self.daemon_chat_generation;
            let chat_id = chat.id.clone();
            let client = client.clone();
            let wake = self.daemon_chat_wake.clone();
            let (tx, rx) = mpsc::channel();
            self.daemon_chat_job = Some(rx);
            thread::spawn(move || {
                let result = run_daemon_chat_poll(
                    &client,
                    generation,
                    chat_id,
                    request_id,
                    last_sequence,
                    force_full,
                    sync_projection,
                );
                let _ = tx.send(result);
                if let Some(wake) = wake {
                    wake.notify();
                }
            });
            return;
        }

        let Some(chat) = self.chat.as_ref() else {
            return;
        };
        let generation = self.daemon_chat_generation;
        let chat_id = chat.id.clone();
        let client = client.clone();
        let wake = self.daemon_chat_wake.clone();
        let (tx, rx) = mpsc::channel();
        self.daemon_chat_job = Some(rx);
        thread::spawn(move || {
            let result =
                run_daemon_chat_snapshot(&client, generation, chat_id, last_sequence, force_full);
            let _ = tx.send(result);
            if let Some(wake) = wake {
                wake.notify();
            }
        });
    }

    fn drain_daemon_chat_job(&mut self) {
        let Some(receiver) = self.daemon_chat_job.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.daemon_chat_job = None;
                return;
            }
        };
        self.daemon_chat_job = None;
        if result.generation != self.daemon_chat_generation {
            return;
        }
        let Some(chat) = self.chat.as_mut() else {
            return;
        };
        if chat.id != result.session_id {
            return;
        }
        if let Some(error) = result.fatal_error {
            if result.request_id.is_some() {
                self.daemon_chat_request = None;
            }
            chat.finish_run(error);
            self.redraw_requested.set(true);
            return;
        }
        if let Some(error) = &result.snapshot_error {
            chat.status = format!("侧聊同步失败：{error}");
            self.daemon_chat_force_full = true;
            self.chat_projection_dirty = true;
        } else if let Some(error) = &result.projection_error {
            chat.status = format!("侧聊同步失败：{error}");
            self.daemon_chat_force_full = true;
            self.chat_projection_dirty = true;
        }
        if result.projection_synced {
            let mut projection_applied = false;
            if let Some(next) = result.projection {
                if next.last_sequence >= chat.projection.last_sequence {
                    chat.projection = next;
                }
                projection_applied = true;
            } else if let Some(base) = result.projection_base {
                match apply_projection_delta(chat, base, &result.projection_events) {
                    Ok(()) => projection_applied = true,
                    Err(error) => {
                        chat.status = format!("侧聊投影增量失败：{error}");
                        chat.projection = SessionProjection::new();
                    }
                }
            } else if result.snapshot_error.is_none() && result.projection_error.is_none() {
                // `show_session` and the local projection already agree on the
                // sequence; there is nothing new to apply.
                projection_applied = true;
            }
            if projection_applied {
                self.daemon_chat_force_full = false;
                if chat.projection.last_sequence >= self.daemon_chat_dirty_sequence {
                    self.chat_projection_dirty = false;
                }
            } else {
                self.daemon_chat_force_full = true;
                self.chat_projection_dirty = true;
            }
        }
        if let Some(request_id) = result
            .request_id
            .or_else(|| self.daemon_chat_request.clone())
        {
            if let Some(status) = result.run_status {
                if run_is_terminal(&status.status) {
                    self.daemon_chat_request = None;
                    chat.finish_run(run_status_text(&status.status));
                } else if status.status == "waiting_approval" {
                    self.daemon_chat_request = Some(request_id);
                    chat.status = "等待审批…（daemon 侧聊暂不支持审批）".to_owned();
                } else {
                    self.daemon_chat_request = Some(request_id);
                }
            } else if result.run_status_not_found {
                self.daemon_chat_request = Some(request_id);
            } else if let Some(status_error) = result.run_status_error {
                self.daemon_chat_request = None;
                chat.finish_run(format!("侧聊状态获取失败：{status_error}"));
            }
        } else if let Some(status) = result
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.run_status.as_deref())
        {
            if result.waiting_approval || status == "waiting_approval" {
                chat.status = "等待审批…（daemon 侧聊暂不支持审批）".to_owned();
            } else if chat.running && run_is_terminal(status) {
                chat.finish_run(run_status_text(status));
            }
        }
        if let Some(status) = result.finished_status {
            chat.finish_run(status);
        }
        self.redraw_requested.set(true);
    }

    fn sync_daemon_chat_sse(&mut self, client: &DaemonClient) {
        let Some(chat) = self.chat.as_ref() else {
            self.daemon_chat_stream = None;
            return;
        };
        let session_id = chat.id.clone();
        let needs_subscribe = self
            .daemon_chat_stream
            .as_ref()
            .is_none_or(|(stream_session, _)| stream_session != &session_id);
        let stream = if needs_subscribe {
            // `/events?after=` is an exclusive cursor and replays every event
            // whose sequence is greater than the supplied value.
            let start = chat.projection.last_sequence;
            let wake = self.daemon_chat_wake.clone();
            client.subscribe_events_with_wake(
                session_id.to_string(),
                start,
                wake.map(|wake| Box::new(move || wake.notify()) as Box<dyn Fn() + Send + 'static>),
            )
        } else {
            let Some((_, stream)) = self.daemon_chat_stream.take() else {
                return;
            };
            stream
        };
        if self.daemon_chat_stream.is_none() {
            self.daemon_chat_stream = Some((session_id.clone(), stream));
        }
        let Some((_, receiver)) = self.daemon_chat_stream.take() else {
            return;
        };
        let mut resync = false;
        let mut disconnected = false;
        for message in receiver.try_iter() {
            match message {
                EventStreamMessage::Canonical(event) => {
                    let kind = event.event_type.as_str();
                    if kind == "resync_required" {
                        resync = true;
                        break;
                    }
                    if matches!(kind, "heartbeat" | "snapshot") {
                        continue;
                    }
                    let Some(chat) = self.chat.as_mut() else {
                        break;
                    };
                    if chat.id != event.session_id {
                        resync = true;
                        break;
                    }
                    let sequence = event.sequence;
                    if sequence <= chat.projection.last_sequence {
                        continue;
                    }
                    if sequence != chat.projection.last_sequence.saturating_add(1)
                        || chat.projection.apply(&event).is_err()
                    {
                        chat.projection = SessionProjection::new();
                        resync = true;
                        break;
                    }
                    self.daemon_chat_dirty_sequence = self.daemon_chat_dirty_sequence.max(sequence);
                    if kind == "run.started" {
                        chat.running = true;
                    } else if let Some(status) = run_event_status(kind) {
                        self.daemon_chat_request = None;
                        chat.finish_run(run_status_text(status));
                    }
                    if chat.projection.last_sequence >= self.daemon_chat_dirty_sequence {
                        self.chat_projection_dirty = false;
                    }
                    self.redraw_requested.set(true);
                }
                EventStreamMessage::Event(value) => {
                    let kind = value["type"].as_str().unwrap_or("");
                    if kind == "resync_required" {
                        resync = true;
                        break;
                    }
                    if matches!(kind, "heartbeat" | "snapshot") {
                        continue;
                    }
                    if let Some(sequence) = value["sequence"].as_u64() {
                        self.daemon_chat_dirty_sequence =
                            self.daemon_chat_dirty_sequence.max(sequence);
                        if self
                            .chat
                            .as_ref()
                            .is_some_and(|chat| chat.projection.last_sequence < sequence)
                        {
                            self.chat_projection_dirty = true;
                        }
                    }
                }
                EventStreamMessage::Disconnected(_) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if resync || disconnected {
            self.daemon_chat_force_full = true;
            self.chat_projection_dirty = true;
            self.daemon_chat_stream = None;
        } else {
            self.daemon_chat_stream = Some((session_id, receiver));
        }
    }

    pub(crate) fn cancel_daemon_chat(&mut self, client: Option<&DaemonClient>) {
        let Some(chat) = self.chat.as_mut() else {
            return;
        };
        chat.cancel.cancel();
        chat.queue.clear();
        self.daemon_chat_generation = self.daemon_chat_generation.wrapping_add(1);
        self.daemon_chat_job = None;
        self.daemon_chat_stream = None;
        self.daemon_chat_dirty_sequence = 0;
        self.daemon_chat_force_full = false;
        self.chat_projection_dirty = false;
        let request = self.daemon_chat_request.take();
        if request.is_some() {
            if let Some(client) = client {
                let client = client.clone();
                let session_id = chat.id.clone();
                thread::spawn(move || {
                    let _ = client.cancel_session(session_id.as_str());
                });
            }
            chat.finish_run("已取消".to_owned());
        }
    }
}

fn run_is_terminal(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "cancelled" | "interrupted")
}

fn run_status_text(status: &str) -> String {
    match status {
        "succeeded" => "已完成".to_owned(),
        "failed" => "运行失败".to_owned(),
        "cancelled" => "已取消".to_owned(),
        "interrupted" => "已中断".to_owned(),
        other => other.to_owned(),
    }
}

fn run_event_status(kind: &str) -> Option<&'static str> {
    match kind {
        "run.completed" => Some("succeeded"),
        "run.failed" => Some("failed"),
        "run.cancelled" => Some("cancelled"),
        "run.interrupted" => Some("interrupted"),
        _ => None,
    }
}

fn apply_projection_delta(
    chat: &mut SideChat,
    base: u64,
    events: &[blora_events::EventEnvelope],
) -> Result<(), String> {
    let current = chat.projection.last_sequence;
    if base > current {
        return Err(format!("投影基线 {base} 超过当前序号 {current}"));
    }
    let mut expected = base.saturating_add(1);
    for event in events {
        if event.session_id != chat.id || event.sequence != expected {
            return Err("投影增量序号不连续".to_owned());
        }
        expected = expected.saturating_add(1);
    }
    for event in events {
        if event.sequence <= current {
            continue;
        }
        chat.projection
            .apply(event)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_daemon_chat_request(
    client: &DaemonClient,
    generation: u64,
    session_id: SessionId,
    route: Option<(String, String)>,
    request: lifecycle::RunRequest,
    request_id: String,
    run_permission: blora_policy::PermissionMode,
    confirmed: bool,
    last_sequence: u64,
    provider: &str,
    model: &str,
) -> DaemonChatResult {
    let mut error = None;
    if let Some((model, provider)) = route
        && (!model.is_empty() || !provider.is_empty())
    {
        let _ = client.set_session_routing(request.id.as_str(), provider.as_str(), model.as_str());
    }
    if error.is_none()
        && let Err(submit_error) = client.submit_main_run(
            &request.id,
            &request_id,
            &request.prompt,
            run_permission,
            confirmed,
            provider,
            model,
            &[],
        )
    {
        error = Some(format!("发送侧聊失败：{submit_error}"));
    }
    let snapshot_sync = if error.is_none() {
        sync_daemon_snapshot(client, &session_id, last_sequence, false)
    } else {
        SnapshotSync::default()
    };
    DaemonChatResult {
        generation,
        session_id,
        projection: snapshot_sync.projection,
        projection_base: snapshot_sync.projection_base,
        projection_events: snapshot_sync.projection_events,
        projection_synced: error.is_none(),
        snapshot: snapshot_sync.snapshot,
        request_id: error.is_none().then_some(request_id),
        run_status: None,
        run_status_not_found: false,
        run_status_error: None,
        fatal_error: error,
        snapshot_error: snapshot_sync.snapshot_error,
        projection_error: snapshot_sync.projection_error,
        waiting_approval: false,
        finished_status: None,
    }
}

fn run_daemon_chat_poll(
    client: &DaemonClient,
    generation: u64,
    session_id: SessionId,
    request_id: String,
    last_sequence: u64,
    force_full: bool,
    sync_projection: bool,
) -> DaemonChatResult {
    let snapshot_sync = if sync_projection {
        sync_daemon_snapshot(client, &session_id, last_sequence, force_full)
    } else {
        SnapshotSync::default()
    };
    let (run_status, run_status_not_found, run_status_error) =
        match client.run_status(session_id.as_str(), &request_id) {
            Ok(status) => (Some(status), false, None),
            Err(crate::daemon_client::DaemonClientError::Http { status: 404, .. }) => {
                (None, true, None)
            }
            Err(error) => (None, false, Some(error.to_string())),
        };
    let waiting_approval = run_status
        .as_ref()
        .is_some_and(|status| status.status == "waiting_approval");
    DaemonChatResult {
        generation,
        session_id,
        projection: snapshot_sync.projection,
        projection_base: snapshot_sync.projection_base,
        projection_events: snapshot_sync.projection_events,
        projection_synced: sync_projection,
        snapshot: snapshot_sync.snapshot,
        request_id: None,
        run_status,
        run_status_not_found,
        run_status_error,
        fatal_error: None,
        snapshot_error: snapshot_sync.snapshot_error,
        projection_error: snapshot_sync.projection_error,
        waiting_approval,
        finished_status: None,
    }
}

fn run_daemon_chat_snapshot(
    client: &DaemonClient,
    generation: u64,
    session_id: SessionId,
    last_sequence: u64,
    force_full: bool,
) -> DaemonChatResult {
    let snapshot_sync = sync_daemon_snapshot(client, &session_id, last_sequence, force_full);
    DaemonChatResult {
        generation,
        session_id,
        projection: snapshot_sync.projection,
        projection_base: snapshot_sync.projection_base,
        projection_events: snapshot_sync.projection_events,
        projection_synced: true,
        snapshot: snapshot_sync.snapshot,
        request_id: None,
        run_status: None,
        run_status_not_found: false,
        run_status_error: None,
        fatal_error: None,
        snapshot_error: snapshot_sync.snapshot_error,
        projection_error: snapshot_sync.projection_error,
        waiting_approval: false,
        finished_status: None,
    }
}

#[derive(Default)]
struct SnapshotSync {
    snapshot: Option<crate::daemon_client::SessionSnapshot>,
    snapshot_error: Option<String>,
    projection_error: Option<String>,
    projection: Option<SessionProjection>,
    projection_base: Option<u64>,
    projection_events: Vec<blora_events::EventEnvelope>,
}

fn sync_daemon_snapshot(
    client: &DaemonClient,
    session_id: &SessionId,
    last_sequence: u64,
    force_full: bool,
) -> SnapshotSync {
    let snapshot = match client.show_session(session_id.as_str()) {
        Ok(snapshot) => snapshot,
        Err(snapshot_error) => {
            return SnapshotSync {
                snapshot_error: Some(snapshot_error.to_string()),
                ..SnapshotSync::default()
            };
        }
    };
    if force_full || last_sequence == 0 {
        let projection = match client.load_canonical_projection(session_id, snapshot.last_sequence)
        {
            Ok(projection) => projection,
            Err(error) => {
                return SnapshotSync {
                    snapshot: Some(snapshot),
                    projection_error: Some(error.to_string()),
                    ..SnapshotSync::default()
                };
            }
        };
        return SnapshotSync {
            snapshot: Some(snapshot),
            projection: Some(projection),
            ..SnapshotSync::default()
        };
    }
    if snapshot.last_sequence < last_sequence {
        return SnapshotSync {
            snapshot: Some(snapshot),
            projection_error: Some("daemon session history sequence regressed".to_owned()),
            ..SnapshotSync::default()
        };
    }
    if snapshot.last_sequence > last_sequence {
        return match client.load_canonical_projection_events(
            session_id,
            last_sequence,
            snapshot.last_sequence,
        ) {
            Ok(projection_events) => SnapshotSync {
                snapshot: Some(snapshot),
                projection_base: Some(last_sequence),
                projection_events,
                ..SnapshotSync::default()
            },
            Err(error) => SnapshotSync {
                snapshot: Some(snapshot),
                projection_error: Some(error.to_string()),
                ..SnapshotSync::default()
            },
        };
    }
    SnapshotSync {
        snapshot: Some(snapshot),
        ..SnapshotSync::default()
    }
}
