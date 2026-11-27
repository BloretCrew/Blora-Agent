// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io::{self, stdout};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
use serde_json::Value;

use crate::daemon_client::{
    ClientLease, DaemonClient, DaemonClientError, EventStreamMessage, SessionSnapshot,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewerSessionRow {
    id: String,
    title: Option<String>,
    status: Option<String>,
    run_status: Option<String>,
    last_sequence: u64,
    preview: Option<String>,
    search_context: Option<String>,
}

impl ViewerSessionRow {
    fn from_search_hit(hit: blora_storage::SearchMatch) -> Self {
        Self {
            id: hit.session_id,
            title: hit.title,
            status: None,
            run_status: None,
            last_sequence: 0,
            preview: None,
            search_context: Some(format!("{}: {}", hit.kind, hit.snippet)),
        }
    }

    fn displayed_status(&self) -> &str {
        if self.status.as_deref() == Some("archived") {
            "archived"
        } else if self.status.is_none() {
            "搜索命中"
        } else {
            self.run_status.as_deref().unwrap_or("idle")
        }
    }

    fn displayed_preview(&self) -> &str {
        self.search_context
            .as_deref()
            .or(self.preview.as_deref())
            .unwrap_or("")
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        execute!(stdout(), EnterAlternateScreen)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen);
    }
}

fn search_rows(hits: Vec<blora_storage::SearchMatch>) -> Vec<ViewerSessionRow> {
    hits.into_iter()
        .map(ViewerSessionRow::from_search_hit)
        .collect()
}

fn hydrate_previews(client: &DaemonClient, sessions: &mut [ViewerSessionRow]) {
    let ids = sessions
        .iter()
        .filter_map(|session| blora_types::SessionId::parse(&session.id).ok())
        .take(50)
        .collect::<Vec<_>>();
    if let Ok(previews) =
        crate::session_picker::SessionPickerBackend::session_message_previews(client, &ids)
    {
        for (id, sequence, preview) in previews {
            if let Some(session) = sessions
                .iter_mut()
                .find(|session| session.id == id.as_str())
            {
                session.preview = preview;
                session.last_sequence = sequence;
            }
        }
    }
}

fn list_sessions(client: &DaemonClient) -> Result<Vec<ViewerSessionRow>, String> {
    crate::session_picker::SessionPickerBackend::session_summaries(client).map(|sessions| {
        sessions
            .into_iter()
            .map(|summary| ViewerSessionRow {
                id: summary.id.to_string(),
                title: summary.title,
                status: Some(summary.status.as_str().to_owned()),
                run_status: summary.latest_run_status,
                last_sequence: summary.last_sequence,
                preview: None,
                search_context: None,
            })
            .collect()
    })
}

fn daemon_usage_lines(
    activity: &blora_storage::UsageActivity,
    page: usize,
    range: usize,
    width: u16,
    height: u16,
    scroll: usize,
) -> Vec<String> {
    let summary = crate::usage_stats::summarize(activity, range, chrono::Utc::now().date_naive());
    let theme = crate::theme::Theme::current();
    let rendered = if page == 0 {
        crate::usage_stats::overview(&summary, width as usize, &theme)
    } else {
        crate::usage_stats::models(&summary, width as usize, &theme)
    };
    let mut lines = rendered
        .lines
        .into_iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    let footer = format!(
        "{} · {} · ←/→ 切页 · r 切换范围 · Esc 返回",
        if page == 0 { "总览" } else { "模型" },
        ["全量", "近 30 天", "近 7 天"][range % 3]
    );
    lines.push(String::new());
    lines.push(footer);
    if lines.is_empty() {
        lines.push("暂无用量统计。".to_owned());
    }
    let max_start = lines.len().saturating_sub(height.max(1) as usize);
    let start = scroll.min(max_start);
    lines
        .into_iter()
        .skip(start)
        .take(height.max(1) as usize)
        .collect()
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct DaemonWorkspaceState {
    version: u32,
    documents: Vec<DaemonWorkspaceDocument>,
    active: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct DaemonWorkspaceDocument {
    path: String,
    cursor: usize,
}

struct DaemonFilePreview {
    path: String,
    lines: Vec<String>,
    contents: String,
    revision: String,
}

struct DaemonDocument {
    path: String,
    contents: String,
    original: String,
    revision: String,
    cursor: usize,
}

impl DaemonDocument {
    fn dirty(&self) -> bool {
        self.contents != self.original
    }

    fn visible_lines(&self, height: usize) -> impl Iterator<Item = (&str, bool)> {
        let prefix = &self.contents[..self.cursor];
        let mut breaks = prefix.rmatch_indices('\n');
        let cursor_line_start = breaks.next().map_or(0, |(offset, _)| offset + 1);
        let start = height
            .checked_sub(1)
            .filter(|&above| above > 0)
            .map_or(cursor_line_start, |above| {
                breaks.nth(above - 1).map_or(0, |(offset, _)| offset + 1)
            });
        let mut offset = start;
        self.contents[start..]
            .split('\n')
            .take(height)
            .map(move |line| {
                let has_cursor = offset == cursor_line_start;
                offset += line.len() + 1;
                (line, has_cursor)
            })
    }

    fn move_cursor_left(&mut self) {
        self.cursor = self.contents[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
    }

    fn move_cursor_right(&mut self) {
        self.cursor += self.contents[self.cursor..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
    }

    fn insert(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.contents.insert_str(self.cursor, &normalized);
        self.cursor += normalized.len();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.contents[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        self.contents.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    fn delete(&mut self) {
        if self.cursor == self.contents.len() {
            return;
        }
        let end = self.cursor
            + self.contents[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        self.contents.replace_range(self.cursor..end, "");
    }
}

fn remember_editor_document(state: &mut DaemonWorkspaceState, document: &DaemonDocument) {
    state.version = 1;
    state.active = Some(document.path.clone());
    if let Some(saved) = state
        .documents
        .iter_mut()
        .find(|saved| saved.path == document.path)
    {
        saved.cursor = document.cursor;
    } else {
        if state.documents.len() >= 64 {
            state.documents.remove(0);
        }
        state.documents.push(DaemonWorkspaceDocument {
            path: document.path.clone(),
            cursor: document.cursor,
        });
    }
}

fn save_daemon_workspace_state(
    client: &DaemonClient,
    session_id: &str,
    state: &DaemonWorkspaceState,
) -> Result<(), String> {
    let serialized = serde_json::to_string(state).map_err(|error| error.to_string())?;
    client
        .update_session_editor_workspace(session_id, &serialized)
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn restored_editor_cursor(state: &DaemonWorkspaceState, path: &str, contents: &str) -> usize {
    let Some(document) = state
        .documents
        .iter()
        .find(|document| document.path == path)
    else {
        return 0;
    };
    let mut cursor = document.cursor.min(contents.len());
    while !contents.is_char_boundary(cursor) {
        cursor = cursor.saturating_sub(1);
    }
    cursor
}

fn workspace_entry_names(response: &Value) -> Vec<String> {
    response["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|entry| entry.trim_end_matches('/') != ".git")
        .map(str::to_owned)
        .collect()
}

fn exit_released_lease(result: &Value) -> bool {
    result["exit_cancelled"] == false
}

fn restore_interrupted_request(
    request_id: &str,
    replacement_request_id: Option<&str>,
    recovery_required: &mut bool,
    recovery_confirmed: &mut bool,
    interrupted_request_id: &mut Option<String>,
    confirmed_replacement_id: &mut Option<String>,
    recovery_history_reviewed: &mut bool,
) {
    *recovery_required = true;
    *interrupted_request_id = Some(request_id.to_owned());
    *confirmed_replacement_id = replacement_request_id.map(str::to_owned);
    *recovery_confirmed = confirmed_replacement_id.is_some();
    *recovery_history_reviewed = *recovery_confirmed;
}

fn can_submit_run(recovery_required: bool, recovery_confirmed: bool) -> bool {
    !recovery_required || recovery_confirmed
}

fn recovery_replacement_request_id(pending: &mut Option<String>) -> &str {
    pending.get_or_insert_with(|| blora_types::SessionId::generate().to_string())
}

fn recovery_history_is_reviewable(complete: bool, gap: bool) -> bool {
    complete && !gap
}

fn can_acknowledge_recovery_review(
    recovery_required: bool,
    history_reviewed: bool,
    recovery_confirmed: bool,
) -> bool {
    recovery_required && history_reviewed && !recovery_confirmed
}

fn event_display_line(sequence: u64, event: &Value) -> String {
    let kind = event["type"].as_str().unwrap_or("event");
    if kind == "run.recovery.acknowledged" {
        return format!(
            "[{sequence}] 用户声明已检查 history={} tools={} workspace={} external_systems={}；request {} → {}（side_effects_verified={}；该声明不证明副作用安全）",
            event["payload"]["history_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["tool_evidence_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["workspace_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["external_systems_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["request_id"].as_str().unwrap_or("unknown"),
            event["payload"]["replacement_request_id"]
                .as_str()
                .unwrap_or("unknown"),
            event["payload"]["side_effects_verified"]
                .as_bool()
                .unwrap_or(false)
        );
    }
    let summary = event["payload"]["text"].as_str().unwrap_or("");
    if summary.is_empty() {
        format!("[{sequence}] {kind}")
    } else {
        format!("[{sequence}] {kind}: {summary}")
    }
}

fn run_request_notice(status: &crate::daemon_client::RunRequestStatus) -> String {
    if status.status == "interrupted" {
        let base = format!(
            "request {}: interrupted (RunId: {}). 结果及副作用未知；",
            status.request_id,
            status.run_id.as_deref().unwrap_or("unknown")
        );
        if let Some(guidance) = &status.recovery_guidance {
            let checks = guidance.checks.join("; ");
            let tools = guidance
                .recorded_tools
                .iter()
                .map(|tool| {
                    format!(
                        "#{} {} {} — {}",
                        tool.sequence,
                        tool.tool.as_deref().unwrap_or("unknown tool"),
                        tool.event,
                        tool.verification_focus
                    )
                })
                .collect::<Vec<_>>();
            format!(
                "{base} outcome={}, automatic_replay={}. 检查：{}。{}。记录的工具事件（不证明副作用）：{}。不要重试旧 ID，也不要宣称 exactly-once。",
                guidance.outcome,
                guidance.automatic_replay,
                checks,
                guidance.next_step,
                if tools.is_empty() {
                    "无/RunId未知".to_owned()
                } else {
                    tools.join("; ")
                }
            )
        } else {
            format!(
                "{base}先检查 canonical history/tool details，再核对工作区与外部系统；只有用户决定继续后才用新 request ID 提交。不要重试旧 ID，也不要宣称 exactly-once。"
            )
        }
    } else {
        format!(
            "request {}: {} (RunId: {}).",
            status.request_id,
            status.status,
            status.run_id.as_deref().unwrap_or("unknown")
        )
    }
}

fn restore_snapshot_recovery_state(
    snapshot: &SessionSnapshot,
    recovery_required: &mut bool,
    recovery_confirmed: &mut bool,
    interrupted_request_id: &mut Option<String>,
    confirmed_replacement_id: &mut Option<String>,
    recovery_history_reviewed: &mut bool,
) {
    if snapshot.run_status.as_deref() == Some("interrupted")
        && let Some(request_id) = snapshot.interrupted_request_id.as_deref()
    {
        restore_interrupted_request(
            request_id,
            snapshot.recovery_replacement_request_id.as_deref(),
            recovery_required,
            recovery_confirmed,
            interrupted_request_id,
            confirmed_replacement_id,
            recovery_history_reviewed,
        );
    }
}

fn interrupted_run_notice(snapshot: &SessionSnapshot) -> Option<&'static str> {
    (snapshot.run_status.as_deref() == Some("interrupted")).then_some(
        "此 session 有 interrupted run；副作用结果未知且不会自动恢复。检查历史/工具详情及工作区后，再决定是否以新请求重新运行。",
    )
}

fn session_is_busy(snapshot: &SessionSnapshot) -> bool {
    !matches!(
        snapshot.run_status.as_deref(),
        None | Some("idle" | "succeeded" | "completed" | "failed" | "cancelled" | "interrupted",)
    )
}

fn pending_input_fields(input: Option<&Value>) -> Option<(&str, &str)> {
    let input = input?;
    Some((input["request_id"].as_str()?, input["question"].as_str()?))
}

fn created_session_index(sessions: &[ViewerSessionRow], created_id: &str) -> Option<usize> {
    sessions.iter().position(|session| session.id == created_id)
}

fn projection_lines(snapshot: &SessionSnapshot, width: usize) -> Vec<ratatui::text::Line<'static>> {
    crate::session_snapshot_view::SessionDisplaySnapshot::from_daemon(snapshot)
        .transcript_ratatui_lines(width, &crate::theme::Theme::current())
}

pub fn run_daemon_client(client: DaemonClient) -> Result<(), Box<dyn std::error::Error>> {
    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut selected = 0usize;
    let mut message =
        "连接到本机 daemon。当前为精简附着界面；可浏览会话 workspace 文件和 Git 状态。".to_owned();
    let mut sessions = list_sessions(&client)?;
    hydrate_previews(&client, &mut sessions);
    let mut lease: Option<(String, ClientLease, Instant)> = None;
    let mut input_mode = false;
    let mut creating_session = false;
    let mut checking_request = false;
    let mut search_mode = false;
    let mut search_query = String::new();
    let mut search_cursor: Option<String> = None;
    let mut mock_run = true;
    let mut prompt = String::new();
    let mut pending_request: Option<(String, String, Instant)> = None;
    let mut recovery_required = false;
    let mut recovery_confirmed = false;
    let mut recovery_history_reviewed = false;
    let mut recovery_checklist_pending = false;
    let mut interrupted_request_id: Option<String> = None;
    let mut confirmed_replacement_id: Option<String> = None;
    let mut pending_recovery_replacement_id: Option<String> = None;
    let mut pending_answer: Option<String> = None;
    let mut pending_approval: Option<String> = None;
    let mut steer_mode = false;
    let mut event_cursor: Option<(String, u64, Instant)> = None;
    let mut event_stream: Option<(String, std::sync::mpsc::Receiver<EventStreamMessage>)> = None;
    let mut transcript_lines: Vec<ratatui::text::Line<'static>> = Vec::new();
    let mut file_browser = false;
    let mut workspace_state = DaemonWorkspaceState {
        version: 1,
        ..DaemonWorkspaceState::default()
    };
    let mut workspace_path = String::new();
    let mut workspace_entries: Vec<String> = Vec::new();
    let mut workspace_selection = 0usize;
    let mut file_preview: Option<DaemonFilePreview> = None;
    let mut file_document: Option<DaemonDocument> = None;
    let mut git_view: Option<Vec<String>> = None;
    let mut git_changed_files: Vec<String> = Vec::new();
    let mut git_commit_mode = 0u8;
    let mut git_commit_message = String::new();
    let mut git_sync_mode = 0u8;
    let mut git_sync_direction: Option<String> = None;
    let mut usage_view: Option<(blora_storage::UsageActivity, usize, usize, usize)> = None;
    let mut usage_cache: Option<(blora_storage::UsageActivity, Instant)> = None;
    let mut mode_picker: Option<usize> = None;
    let mut session_mode: Option<String> = None;
    let mut redraw = true;
    loop {
        if selected >= sessions.len() && !sessions.is_empty() {
            selected = sessions.len() - 1;
        }
        let draw = |frame: &mut ratatui::Frame<'_>| {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(5), Constraint::Length(3)])
                .split(frame.area());
            let show_transcript = lease.is_some()
                && mode_picker.is_none()
                && usage_view.is_none()
                && git_view.is_none()
                && file_document.is_none()
                && !file_browser;
            let items = if show_transcript {
                Vec::new()
            } else if let Some(selected_mode) = mode_picker {
                crate::view::MODE_OPTIONS
                    .iter()
                    .enumerate()
                    .map(|(index, option)| {
                        let marker = if session_mode.as_deref() == Some(option.mode.as_str()) {
                            "●"
                        } else {
                            "○"
                        };
                        ListItem::new(format!(
                            "{marker} {} · {}",
                            option.title, option.description
                        ))
                        .style(if index == selected_mode {
                            Style::default().fg(Color::Black).bg(Color::Cyan)
                        } else {
                            Style::default()
                        })
                    })
                    .collect::<Vec<_>>()
            } else if let Some((activity, page, range, scroll)) = &usage_view {
                daemon_usage_lines(
                    activity,
                    *page,
                    *range,
                    chunks[0].width,
                    chunks[0].height,
                    *scroll,
                )
                .into_iter()
                .map(ListItem::new)
                .collect::<Vec<_>>()
            } else if let Some(lines) = &git_view {
                lines.iter().cloned().map(ListItem::new).collect::<Vec<_>>()
            } else if let Some(document) = &file_document {
                document
                    .visible_lines(chunks[0].height.saturating_sub(2) as usize)
                    .map(|(line, has_cursor)| {
                        if has_cursor {
                            ListItem::new(format!("{line}  ◀"))
                        } else {
                            ListItem::new(line)
                        }
                    })
                    .collect::<Vec<_>>()
            } else if file_browser {
                if let Some(preview) = &file_preview {
                    std::iter::once(ListItem::new(format!(
                        "{}  [e 编辑 · Enter 返回]",
                        preview.path
                    )))
                    .chain(preview.lines.iter().cloned().map(ListItem::new))
                    .collect::<Vec<_>>()
                } else {
                    workspace_entries
                        .iter()
                        .enumerate()
                        .map(|(index, entry)| {
                            ListItem::new(entry.clone()).style(if index == workspace_selection {
                                Style::default().fg(Color::Black).bg(Color::Cyan)
                            } else {
                                Style::default()
                            })
                        })
                        .collect::<Vec<_>>()
                }
            } else {
                sessions
                    .iter()
                    .enumerate()
                    .map(|(index, session)| {
                        let title = session.title.as_deref().unwrap_or("(无标题)");
                        let status = session.displayed_status();
                        let snippet = session.displayed_preview();
                        let line = if snippet.is_empty() {
                            format!("{title}  {status}  {}", session.id)
                        } else {
                            format!("{title}  {snippet}  {}", session.id)
                        };
                        ListItem::new(line).style(if index == selected {
                            Style::default().fg(Color::Black).bg(Color::Cyan)
                        } else {
                            Style::default()
                        })
                    })
                    .collect::<Vec<_>>()
            };
            let selected_session_archived = sessions
                .get(selected)
                .is_some_and(|session| session.status.as_deref() == Some("archived"));
            let title = if mode_picker.is_some() {
                "Session mode · ↑/↓ select · Enter apply · Esc cancel"
            } else if usage_view.is_some() {
                "Usage activity · ←/→ page · r range · R refresh · ↑/↓ scroll · Esc back"
            } else if file_document.is_some() {
                "Workspace editor · Ctrl+S save · Esc back · dirty edits are local until saved"
            } else if git_sync_mode == 2 {
                "Remote sync confirmation · y execute · n/Esc cancel"
            } else if git_sync_mode == 1 {
                "Choose remote sync · p pull · u push · Esc cancel"
            } else if git_commit_mode == 2 {
                "Commit confirmation · y commit · n/Esc cancel"
            } else if git_view.is_some() {
                "Git workspace · c commit · s sync · y confirm · Esc back"
            } else if file_browser {
                "Workspace · ↑/↓ select · Enter open · r refresh · Esc back"
            } else if lease.is_some() {
                "Session · M mode · f files · g Git · r run · p mock · u check request · ! acknowledge recovery review · R refresh · a approve · i answer · s steer · h history · q exit"
            } else if search_mode {
                "Search sessions · Enter search · n next page · Esc cancel"
            } else if selected_session_archived {
                "Blora daemon viewer · ↑/↓ select · Enter attach · f fork · u resume · / search · n next · c new · R refresh · q quit"
            } else {
                "Blora daemon viewer · ↑/↓ select · Enter attach · f fork · / search · n next · c new · R refresh · q quit"
            };
            if show_transcript {
                let inner = Block::default()
                    .title(title)
                    .borders(Borders::ALL)
                    .inner(chunks[0]);
                frame.render_widget(
                    Block::default().title(title).borders(Borders::ALL),
                    chunks[0],
                );
                crate::conversation::render_readonly_lines(
                    frame,
                    inner,
                    &transcript_lines,
                    0,
                    None,
                    &crate::theme::Theme::current(),
                );
            } else {
                frame.render_widget(
                    List::new(items).block(Block::default().title(title).borders(Borders::ALL)),
                    chunks[0],
                );
            }
            frame.render_widget(
                Paragraph::new(if let Some((_, page, range, _)) = usage_view.as_ref() {
                    format!(
                        "{} · {}",
                        if *page == 0 { "总览" } else { "模型" },
                        ["全量", "近 30 天", "近 7 天"][*range % 3]
                    )
                } else if search_mode {
                    format!("Search: {search_query}")
                } else if input_mode {
                    let action = if git_commit_mode == 1 {
                        "Git 提交说明（输入后还需 y 二次确认）"
                    } else if creating_session {
                        "新会话标题（可留空）"
                    } else if checking_request {
                        "检查 run request ID（只读）"
                    } else if pending_answer.is_some() {
                        "回答"
                    } else if steer_mode {
                        "追加指导"
                    } else if mock_run {
                        "Mock run prompt"
                    } else {
                        "Run prompt"
                    };
                    format!("{action}: {prompt}  (Enter 提交，Esc 取消)")
                } else {
                    message.clone()
                })
                .block(Block::default().borders(Borders::ALL).title(
                    if usage_view.is_some() {
                        "Usage activity"
                    } else if search_mode {
                        "Session Search"
                    } else if input_mode {
                        "Daemon 操作"
                    } else {
                        "Status"
                    },
                )),
                chunks[1],
            );
        };
        if std::mem::take(&mut redraw) {
            terminal.draw(draw)?;
        }

        if let Some((session_id, current, renewed_at)) = &mut lease {
            if renewed_at.elapsed() >= Duration::from_secs((current.lease_seconds / 2).max(1)) {
                match client.heartbeat(session_id, &current.client_id) {
                    Ok(next) => {
                        *current = next;
                        *renewed_at = Instant::now();
                    }
                    Err(error) => {
                        message = format!("lease 已失效：{error}。请选择会话重新附着。");
                        lease.take();
                        event_cursor = None;
                        event_stream = None;
                        redraw = true;
                    }
                }
            }
        }

        if let Some((session_id, cursor, _)) = &mut event_cursor {
            if event_stream
                .as_ref()
                .is_none_or(|(stream_session, _)| stream_session != session_id)
            {
                event_stream = Some((
                    session_id.clone(),
                    client.subscribe_events(session_id.clone(), *cursor),
                ));
            }
            let mut needs_replay = false;
            if let Some((_, receiver)) = &event_stream {
                loop {
                    match receiver.try_recv() {
                        Ok(EventStreamMessage::Event(item)) => {
                            let kind = item["type"].as_str().unwrap_or("event");
                            if kind == "resync_required" {
                                needs_replay = true;
                                break;
                            }
                            if matches!(kind, "heartbeat" | "snapshot") {
                                continue;
                            }
                            let sequence = item["sequence"].as_u64().unwrap_or(0);
                            if sequence > cursor.saturating_add(1) {
                                needs_replay = true;
                                break;
                            }
                            if sequence > *cursor {
                                redraw = true;
                                *cursor = sequence;
                                transcript_lines.push(ratatui::text::Line::raw(
                                    event_display_line(sequence, &item),
                                ));
                                message = format!("daemon 新事件：{kind}，cursor={sequence}");
                            }
                        }
                        Ok(EventStreamMessage::Disconnected(error)) => {
                            redraw = true;
                            message = format!("SSE 断开，正在按 cursor 重连：{error}");
                            event_stream = None;
                            break;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            event_stream = None;
                            break;
                        }
                    }
                }
            }
            if needs_replay || event_stream.is_none() {
                event_stream = None;
                let mut replayed = 0usize;
                let mut replay_error = None;
                'replay: loop {
                    match client.event_page(session_id, *cursor, 200) {
                        Ok(page) => {
                            for item in &page.events {
                                let sequence = item.sequence;
                                if cursor.checked_add(1) != Some(sequence) {
                                    replay_error =
                                        Some(format!("历史序号不连续：{cursor} → {sequence}"));
                                    break 'replay;
                                }
                                *cursor = sequence;
                                replayed += 1;
                                transcript_lines.push(ratatui::text::Line::raw(event_display_line(
                                    sequence,
                                    &serde_json::json!({"type":item.event_type,"payload":item.payload}),
                                )));
                            }
                            if page.next_after != *cursor
                                || (page.has_more && page.events.is_empty())
                            {
                                replay_error = Some("历史分页游标不一致".to_owned());
                                break;
                            }
                            if !page.has_more {
                                break;
                            }
                        }
                        Err(error) => {
                            replay_error = Some(error.to_string());
                            break;
                        }
                    }
                }
                if let Some(error) = replay_error {
                    let notice = format!("历史事件同步失败：{error}");
                    redraw |= replayed > 0 || message != notice;
                    message = notice;
                } else {
                    if replayed > 0 {
                        redraw = true;
                        message = format!(
                            "已从 canonical history 补放 {replayed} 项，cursor={}",
                            *cursor
                        );
                    }
                    event_stream = Some((
                        session_id.clone(),
                        client.subscribe_events(session_id.clone(), *cursor),
                    ));
                }
            }
        }

        if let Some((session_id, request_id, checked_at)) = &mut pending_request {
            if checked_at.elapsed() >= Duration::from_millis(250) {
                *checked_at = Instant::now();
                match client.run_status(session_id, request_id) {
                    Ok(status)
                        if matches!(
                            status.status.as_str(),
                            "succeeded" | "failed" | "cancelled" | "interrupted"
                        ) =>
                    {
                        redraw = true;
                        let interrupted = status.status == "interrupted";
                        message = format!("Run {}: {}", request_id, status.status);
                        if interrupted {
                            restore_interrupted_request(
                                request_id,
                                status.recovery_replacement_request_id.as_deref(),
                                &mut recovery_required,
                                &mut recovery_confirmed,
                                &mut interrupted_request_id,
                                &mut confirmed_replacement_id,
                                &mut recovery_history_reviewed,
                            );
                            if let Some(snapshot) = lease
                                .as_ref()
                                .and_then(|(session_id, _, _)| client.show_session(session_id).ok())
                                && let Some(notice) = interrupted_run_notice(&snapshot)
                            {
                                message = notice.to_owned();
                            }
                        }
                        pending_request = None;
                        if let Ok(mut current) = list_sessions(&client) {
                            hydrate_previews(&client, &mut current);
                            sessions = current;
                        }
                        if let Some((session_id, _, _)) = lease.as_ref()
                            && let Ok(snapshot) = client.show_session(session_id)
                        {
                            transcript_lines = projection_lines(
                                &snapshot,
                                terminal
                                    .size()
                                    .map(|size| size.width as usize)
                                    .unwrap_or(80),
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let notice = format!("读取 run 状态失败：{error}");
                        redraw |= message != notice;
                        message = notice;
                    }
                }
            }
        }

        if !event::poll(if redraw {
            Duration::ZERO
        } else {
            Duration::from_millis(100)
        })? {
            continue;
        }
        redraw = true;
        let key = match event::read()? {
            Event::Paste(text) if file_document.is_some() => {
                if let Some(document) = file_document.as_mut() {
                    if document.contents.len().saturating_add(text.len()) <= 2 * 1024 * 1024 {
                        document.insert(&text);
                    } else {
                        message = "粘贴内容超出 2 MiB 文件上限，未插入。".to_owned();
                    }
                }
                continue;
            }
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                key
            }
            _ => continue,
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if let Some(selected_mode) = mode_picker {
            match key.code {
                KeyCode::Esc => {
                    mode_picker = None;
                    message = "已取消 session mode 切换。".to_owned();
                }
                KeyCode::Up => mode_picker = Some(selected_mode.saturating_sub(1)),
                KeyCode::Down => {
                    mode_picker =
                        Some((selected_mode + 1).min(crate::view::MODE_OPTIONS.len() - 1));
                }
                KeyCode::Enter => {
                    let Some((session_id, _, _)) = lease.as_ref() else {
                        mode_picker = None;
                        message = "session lease 已失效；不能切换 mode。".to_owned();
                        continue;
                    };
                    let session_id = session_id.clone();
                    let option = crate::view::MODE_OPTIONS[selected_mode];
                    match crate::session_actions::SessionModeBackend::set_session_mode(
                        &client,
                        &session_id,
                        option.mode,
                    ) {
                        Ok(_) => match client.show_session(&session_id) {
                            Ok(snapshot) => {
                                let sequence = snapshot.last_sequence;
                                session_mode = Some(snapshot.mode.clone());
                                transcript_lines = projection_lines(
                                    &snapshot,
                                    terminal
                                        .size()
                                        .map(|size| size.width as usize)
                                        .unwrap_or(80),
                                );
                                event_cursor = Some((session_id.clone(), sequence, Instant::now()));
                                event_stream = Some((
                                    session_id.clone(),
                                    client.subscribe_events(session_id.clone(), sequence),
                                ));
                                message = format!("session mode 已切换为 {}。", option.title);
                                mode_picker = None;
                            }
                            Err(error) => message = format!("mode 已保存但快照刷新失败：{error}"),
                        },
                        Err(error) => message = format!("session mode 切换失败：{error}"),
                    }
                }
                _ => {}
            }
            continue;
        }
        if key.code == KeyCode::Char('R') && usage_view.is_some() {
            match crate::usage_backend::UsageActivityBackend::usage_activity(&client, 100_000) {
                Ok(activity) => {
                    usage_cache = Some((activity.clone(), Instant::now()));
                    if let Some((view_activity, _, _, scroll)) = usage_view.as_mut() {
                        *view_activity = activity;
                        *scroll = 0;
                    }
                    message = "用量统计已刷新。".to_owned();
                }
                Err(error) => message = format!("刷新用量统计失败：{error}"),
            }
            continue;
        }
        if let Some((_activity, page, range, scroll)) = usage_view.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    usage_view = None;
                    message = "已关闭用量统计。".to_owned();
                }
                KeyCode::Left => *page = page.saturating_sub(1),
                KeyCode::Right => *page = (*page + 1).min(1),
                KeyCode::Char('r') => {
                    *range = (*range + 1) % 3;
                    *scroll = 0;
                }
                KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::Down => *scroll = (*scroll + 1).min(1_000_000),
                _ => {}
            }
            continue;
        }
        if recovery_checklist_pending {
            match key.code {
                KeyCode::Char('y') => {
                    recovery_checklist_pending = false;
                    let Some((session_id, active, _)) = lease.as_ref() else {
                        message = "session lease 已失效，未写入恢复核对清单。".to_owned();
                        continue;
                    };
                    let Some(interrupted_request_id) = interrupted_request_id.as_deref() else {
                        message = "缺少 interrupted request ID，无法记录恢复确认。".to_owned();
                        continue;
                    };
                    let replacement_request_id =
                        recovery_replacement_request_id(&mut pending_recovery_replacement_id)
                            .to_owned();
                    match client.acknowledge_interrupted_run(
                        session_id,
                        interrupted_request_id,
                        &active.client_id,
                        &replacement_request_id,
                        true,
                        true,
                        true,
                        true,
                    ) {
                        Ok(response)
                            if response["acknowledged"] == true
                                && response["side_effects_verified"] == false
                                && response["history_reviewed"] == true
                                && response["tool_evidence_reviewed"] == true
                                && response["workspace_reviewed"] == true
                                && response["external_systems_reviewed"] == true =>
                        {
                            recovery_confirmed = true;
                            confirmed_replacement_id = Some(replacement_request_id);
                            pending_recovery_replacement_id = None;
                            message = "已记录你声明检查过的 history/tools/workspace/external systems。该记录不证明副作用安全；下一次 run 使用新 request ID。".to_owned();
                        }
                        Ok(_) => {
                            message = "daemon 未返回完整核对回执；仍禁止提交新 run。".to_owned();
                        }
                        Err(error) => {
                            message = format!("恢复核对清单未持久化，仍禁止提交新 run：{error}");
                        }
                    }
                }
                KeyCode::Char('n') | KeyCode::Esc => {
                    recovery_checklist_pending = false;
                    pending_recovery_replacement_id = None;
                    message = "已取消恢复核对确认；不会提交 replacement run。".to_owned();
                }
                _ => message = "按 y 确认四类已检查项，或按 n/Esc 取消。".to_owned(),
            }
            continue;
        }
        if let Some(document) = file_document.as_mut() {
            match key.code {
                KeyCode::Esc if document.dirty() => {
                    message =
                        "草稿尚未保存；Ctrl+S 保存，Ctrl+Q 明确放弃，Esc 保留在编辑器。".to_owned();
                }
                KeyCode::Esc => {
                    let Some((session_id, _, _)) = lease.as_ref() else {
                        message = "session lease 已失效；文件编辑状态无法保存，仍保留在编辑器。"
                            .to_owned();
                        continue;
                    };
                    remember_editor_document(&mut workspace_state, document);
                    if let Err(error) =
                        save_daemon_workspace_state(&client, session_id, &workspace_state)
                    {
                        message = format!("editor 位置状态未保存，仍保留在编辑器：{error}");
                    } else {
                        file_document = None;
                        message = "已返回文件预览；位置状态已保存。".to_owned();
                    }
                }
                KeyCode::Char('q')
                    if key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    if let Some((session_id, _, _)) = lease.as_ref() {
                        remember_editor_document(&mut workspace_state, document);
                        if let Err(error) =
                            save_daemon_workspace_state(&client, session_id, &workspace_state)
                        {
                            message = format!("草稿已放弃；editor 位置状态未保存：{error}");
                        } else {
                            message = "已明确放弃未保存草稿；editor 位置状态已保存。".to_owned();
                        }
                    }
                    file_document = None;
                }
                KeyCode::Char('s')
                    if key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    if !document.dirty() {
                        message = format!("{} 没有未保存修改。", document.path);
                        continue;
                    }
                    let Some((session_id, _, _)) = lease.as_ref() else {
                        message = "session lease 已失效，草稿仍保留在当前界面。".to_owned();
                        continue;
                    };
                    match client.write_workspace_file(
                        session_id,
                        &document.path,
                        &document.contents,
                        &document.revision,
                    ) {
                        Ok(receipt) => {
                            document.revision = receipt["revision"]
                                .as_str()
                                .unwrap_or(&document.revision)
                                .to_owned();
                            document.original = document.contents.clone();
                            remember_editor_document(&mut workspace_state, document);
                            let state_save_error =
                                save_daemon_workspace_state(&client, session_id, &workspace_state)
                                    .err();
                            if let Some(preview) = file_preview.as_mut() {
                                if preview.path == document.path {
                                    preview.contents = document.contents.clone();
                                    preview.revision = document.revision.clone();
                                    preview.lines = document
                                        .contents
                                        .lines()
                                        .take(200)
                                        .map(str::to_owned)
                                        .collect();
                                }
                            }
                            message = format!("已保存 {}。", document.path);
                            if let Some(error) = state_save_error {
                                message.push_str(&format!(" editor 位置状态保存失败：{error}"));
                            }
                        }
                        Err(error) => {
                            message = format!(
                                "保存失败，草稿仍保留；若为 409，请重新读取并手动比较：{error}"
                            )
                        }
                    }
                }
                KeyCode::Left => document.move_cursor_left(),
                KeyCode::Right => document.move_cursor_right(),
                KeyCode::Home => {
                    document.cursor = document.contents[..document.cursor]
                        .rfind('\n')
                        .map_or(0, |index| index + 1);
                }
                KeyCode::End => {
                    document.cursor += document.contents[document.cursor..]
                        .find('\n')
                        .unwrap_or(document.contents.len() - document.cursor);
                }
                KeyCode::Backspace => document.backspace(),
                KeyCode::Delete => document.delete(),
                KeyCode::Enter => document.insert("\n"),
                KeyCode::Tab => document.insert("\t"),
                KeyCode::Char(character)
                    if !key.modifiers.intersects(
                        crossterm::event::KeyModifiers::CONTROL
                            | crossterm::event::KeyModifiers::ALT
                            | crossterm::event::KeyModifiers::SUPER,
                    ) =>
                {
                    document.insert(&character.to_string());
                }
                _ => {}
            }
            continue;
        }
        if git_view.is_some() && !input_mode {
            match key.code {
                KeyCode::Esc if git_sync_mode > 0 => {
                    git_sync_mode = 0;
                    git_sync_direction = None;
                    message = "已取消 Git sync。".to_owned();
                }
                KeyCode::Char('s') if git_sync_mode == 0 && git_commit_mode == 0 => {
                    git_sync_mode = 1;
                    message = "选择远端同步方向：p pull 或 u push；随后仍需按 y 确认。".to_owned();
                }
                KeyCode::Char('p' | 'u') if git_sync_mode == 1 => {
                    let direction = if key.code == KeyCode::Char('p') {
                        "pull"
                    } else {
                        "push"
                    };
                    git_sync_direction = Some(direction.to_owned());
                    git_sync_mode = 2;
                    message =
                        format!("即将执行 Git {direction}；确认远端状态与方向后按 y，按 n 取消。");
                }
                KeyCode::Char('y') if git_sync_mode == 2 => {
                    let Some((session_id, _, _)) = lease.as_ref() else {
                        git_sync_mode = 0;
                        git_sync_direction = None;
                        message = "session lease 已失效，未执行 Git sync。".to_owned();
                        continue;
                    };
                    let direction = git_sync_direction.clone().unwrap_or_default();
                    match client.git_sync(session_id, &direction) {
                        Ok(result) => {
                            git_view = None;
                            git_sync_mode = 0;
                            git_sync_direction = None;
                            message = format!(
                                "Git {direction} 完成：{}",
                                result["output"].as_str().unwrap_or("完成")
                            );
                        }
                        Err(error) => {
                            git_sync_mode = 0;
                            git_sync_direction = None;
                            message = format!("Git sync 失败；未隐藏原状态：{error}");
                        }
                    }
                }
                KeyCode::Char('n') if git_sync_mode > 0 => {
                    git_sync_mode = 0;
                    git_sync_direction = None;
                    message = "已取消 Git sync；未发送请求。".to_owned();
                }
                KeyCode::Esc if git_commit_mode == 2 => {
                    git_commit_mode = 0;
                    git_commit_message.clear();
                    message = "已取消 Git 提交确认。".to_owned();
                }
                KeyCode::Esc if git_commit_mode == 0 => {
                    git_view = None;
                    message = "已关闭 Git 工作区视图。".to_owned();
                }
                KeyCode::Char('c') if git_commit_mode == 0 => {
                    if git_changed_files.is_empty() {
                        message = "没有可提交的变更文件。".to_owned();
                    } else {
                        git_commit_mode = 1;
                        prompt.clear();
                        input_mode = true;
                        message = "请输入提交说明；提交前还需要一次明确确认。".to_owned();
                    }
                }
                KeyCode::Char('y') if git_commit_mode == 2 => {
                    let Some((session_id, _, _)) = lease.as_ref() else {
                        git_commit_mode = 0;
                        message = "session lease 已失效，未提交。".to_owned();
                        continue;
                    };
                    match client.git_commit(session_id, &git_commit_message, &git_changed_files) {
                        Ok(result) => {
                            git_view = None;
                            git_commit_mode = 0;
                            git_changed_files.clear();
                            git_commit_message.clear();
                            message = format!(
                                "Git commit 完成：{}",
                                result["output"].as_str().unwrap_or("完成")
                            );
                        }
                        Err(error) => {
                            git_commit_mode = 0;
                            git_commit_message.clear();
                            message = format!("Git commit 失败；未隐藏工作区状态：{error}");
                        }
                    }
                }
                KeyCode::Char('n') if git_commit_mode == 2 => {
                    git_commit_mode = 0;
                    git_commit_message.clear();
                    message = "已取消 Git commit。".to_owned();
                }
                _ => {}
            }
            continue;
        }
        if file_browser {
            match key.code {
                KeyCode::Char('e') if file_preview.is_some() => {
                    let preview = file_preview.as_ref().unwrap();
                    if preview.contents.len() > 2 * 1024 * 1024 || preview.contents.contains('\0') {
                        message = "该文件超过编辑大小限制或包含二进制内容，保持只读。".to_owned();
                        continue;
                    }
                    let cursor =
                        restored_editor_cursor(&workspace_state, &preview.path, &preview.contents);
                    file_document = Some(DaemonDocument {
                        path: preview.path.clone(),
                        contents: preview.contents.clone(),
                        original: preview.contents.clone(),
                        revision: preview.revision.clone(),
                        cursor,
                    });
                    message = format!(
                        "编辑：{}。Ctrl+S 保存；stale revision 会拒绝覆盖。",
                        preview.path
                    );
                }
                KeyCode::Esc => {
                    if file_preview.is_some() {
                        file_preview = None;
                        message = format!(
                            "目录：{}",
                            if workspace_path.is_empty() {
                                "."
                            } else {
                                &workspace_path
                            }
                        );
                    } else if workspace_path.is_empty() {
                        file_browser = false;
                        message = "已关闭 workspace 浏览。".to_owned();
                    } else if let Some((session_id, _, _)) = lease.as_ref() {
                        let parent = std::path::Path::new(&workspace_path)
                            .parent()
                            .filter(|path| !path.as_os_str().is_empty())
                            .map(|path| path.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        match client.workspace_list(session_id, &parent) {
                            Ok(result) => {
                                workspace_path = parent;
                                workspace_entries = workspace_entry_names(&result);
                                workspace_selection = 0;
                                message = format!(
                                    "目录：{}",
                                    if workspace_path.is_empty() {
                                        "."
                                    } else {
                                        &workspace_path
                                    }
                                );
                            }
                            Err(error) => message = format!("返回上级目录失败：{error}"),
                        }
                    }
                }
                KeyCode::Char('r') if file_preview.is_none() => {
                    if let Some((session_id, _, _)) = lease.as_ref() {
                        match client.workspace_list(session_id, &workspace_path) {
                            Ok(result) => {
                                workspace_entries = workspace_entry_names(&result);
                                workspace_selection = workspace_selection
                                    .min(workspace_entries.len().saturating_sub(1));
                                message = "workspace 目录已刷新。".to_owned();
                            }
                            Err(error) => message = format!("刷新 workspace 失败：{error}"),
                        }
                    }
                }
                KeyCode::Up if file_preview.is_none() && workspace_selection > 0 => {
                    workspace_selection -= 1;
                }
                KeyCode::Down
                    if file_preview.is_none()
                        && workspace_selection + 1 < workspace_entries.len() =>
                {
                    workspace_selection += 1;
                }
                KeyCode::Enter => {
                    if file_preview.take().is_some() {
                        message = format!(
                            "目录：{}",
                            if workspace_path.is_empty() {
                                "."
                            } else {
                                &workspace_path
                            }
                        );
                    } else if let Some(entry) = workspace_entries.get(workspace_selection).cloned()
                    {
                        let child = entry.trim_end_matches('/');
                        let path = if workspace_path.is_empty() {
                            child.to_owned()
                        } else {
                            format!("{workspace_path}/{child}")
                        };
                        if entry.ends_with('/') {
                            if let Some((session_id, _, _)) = lease.as_ref() {
                                match client.workspace_list(session_id, &path) {
                                    Ok(result) => {
                                        workspace_path = path;
                                        workspace_entries = workspace_entry_names(&result);
                                        workspace_selection = 0;
                                        message = format!("目录：{workspace_path}");
                                    }
                                    Err(error) => message = format!("读取目录失败：{error}"),
                                }
                            }
                        } else if let Some((session_id, _, _)) = lease.as_ref() {
                            match client.workspace_file(session_id, &path) {
                                Ok(result) => {
                                    let Some(contents) = result["contents"].as_str() else {
                                        message = "daemon 未返回 UTF-8 文本，文件保持不可编辑。"
                                            .to_owned();
                                        continue;
                                    };
                                    let Some(revision) = result["revision"].as_str() else {
                                        message =
                                            "daemon 未返回文件 revision，拒绝打开可编辑副本。"
                                                .to_owned();
                                        continue;
                                    };
                                    if contents.len() > 2 * 1024 * 1024 || contents.contains('\0') {
                                        message =
                                            "文件超过编辑大小限制或包含二进制内容，保持只读。"
                                                .to_owned();
                                        continue;
                                    }
                                    let lines =
                                        contents.lines().take(200).map(str::to_owned).collect();
                                    file_preview = Some(DaemonFilePreview {
                                        path: path.clone(),
                                        lines,
                                        contents: contents.to_owned(),
                                        revision: revision.to_owned(),
                                    });
                                    message =
                                        format!("文件预览：{path}（最多显示前 200 行，按 e 编辑）");
                                }
                                Err(error) => message = format!("读取文件失败：{error}"),
                            }
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if search_mode {
            match key.code {
                KeyCode::Esc => {
                    search_mode = false;
                    search_query.clear();
                    search_cursor = None;
                    if let Ok(current) = list_sessions(&client) {
                        sessions = current;
                    }
                    message = "已退出会话搜索。".to_owned();
                }
                KeyCode::Enter => {
                    match crate::session_picker::SessionPickerBackend::session_search_page(
                        &client,
                        &search_query,
                        20,
                        None,
                    ) {
                        Ok((hits, cursor)) => {
                            sessions = search_rows(hits);
                            search_cursor = match cursor {
                                Some(crate::session_picker::SearchCursor::Opaque(cursor)) => {
                                    Some(cursor)
                                }
                                _ => None,
                            };
                            search_mode = false;
                            selected = 0;
                            message = format!("搜索命中 {} 项。", sessions.len());
                        }
                        Err(error) => message = format!("搜索失败：{error}"),
                    }
                }
                KeyCode::Backspace => {
                    search_query.pop();
                }
                KeyCode::Char(ch) => search_query.push(ch),
                _ => {}
            }
            continue;
        }
        if input_mode {
            match key.code {
                KeyCode::Esc => {
                    input_mode = false;
                    prompt.clear();
                    pending_answer = None;
                    steer_mode = false;
                    creating_session = false;
                    checking_request = false;
                    if git_commit_mode == 1 {
                        git_commit_mode = 0;
                        git_commit_message.clear();
                    }
                    message = "已取消输入。".to_owned();
                }
                KeyCode::Enter if git_commit_mode == 1 => {
                    if prompt.trim().is_empty() {
                        message = "提交说明不能为空。".to_owned();
                    } else {
                        git_commit_message = prompt.trim().to_owned();
                        prompt.clear();
                        input_mode = false;
                        git_commit_mode = 2;
                        message = format!(
                            "将提交 {} 个变更文件：{}。按 y 明确确认提交，n 取消。",
                            git_changed_files.len(),
                            git_commit_message
                        );
                    }
                }
                KeyCode::Enter if creating_session => {
                    let title = (!prompt.trim().is_empty()).then_some(prompt.trim());
                    match client.create_session(title) {
                        Ok(created) => {
                            let created_id = created["id"].as_str().map(str::to_owned);
                            match (created_id, list_sessions(&client)) {
                                (None, _) => {
                                    message = "会话已创建，但 daemon 响应缺少有效 session ID；保留当前选择。".to_owned();
                                }
                                (Some(_), Err(error)) => {
                                    message = format!("会话已创建，但刷新列表失败：{error}");
                                }
                                (Some(created_id), Ok(mut current)) => {
                                    hydrate_previews(&client, &mut current);
                                    if let Some(created_index) =
                                        created_session_index(&current, &created_id)
                                    {
                                        sessions = current;
                                        selected = created_index;
                                        search_cursor = None;
                                        search_query.clear();
                                        message =
                                            format!("已在 daemon 创建并选中新会话 {created_id}。");
                                    } else {
                                        message = format!(
                                            "会话 {created_id} 已创建，但刷新列表中暂不可见；保留当前选择。"
                                        );
                                    }
                                }
                            }
                            prompt.clear();
                            creating_session = false;
                            input_mode = false;
                        }
                        Err(error) => message = format!("创建会话失败：{error}"),
                    }
                }
                KeyCode::Enter => {
                    let Some((session_id, _, _)) = lease.as_ref() else {
                        input_mode = false;
                        message = "未附着 session，不能提交操作。".to_owned();
                        continue;
                    };
                    if let Some(request_id) = pending_answer.clone() {
                        let answer = (!prompt.trim().is_empty()).then_some(prompt.as_str());
                        match crate::session_actions::SessionInputBackend::submit_answer(
                            &client,
                            session_id,
                            &request_id,
                            answer,
                        ) {
                            Ok(()) => {
                                message = "已提交用户回答。".to_owned();
                                pending_answer = None;
                                prompt.clear();
                                input_mode = false;
                            }
                            Err(error) => message = format!("回答失败：{error}"),
                        }
                    } else if steer_mode {
                        if prompt.trim().is_empty() {
                            message = "指导内容不能为空。".to_owned();
                        } else {
                            match client.steer(session_id, &prompt) {
                                Ok(_) => {
                                    message = "已将指导排入共享 session。".to_owned();
                                    prompt.clear();
                                    steer_mode = false;
                                    input_mode = false;
                                }
                                Err(error) => message = format!("追加指导失败：{error}"),
                            }
                        }
                    } else if checking_request {
                        let request_id = prompt.trim();
                        if request_id.is_empty() {
                            message = "request ID 不能为空。".to_owned();
                        } else {
                            match client.run_status(session_id, request_id) {
                                Ok(status) => {
                                    if status.status == "interrupted" {
                                        restore_interrupted_request(
                                            &status.request_id,
                                            status.recovery_replacement_request_id.as_deref(),
                                            &mut recovery_required,
                                            &mut recovery_confirmed,
                                            &mut interrupted_request_id,
                                            &mut confirmed_replacement_id,
                                            &mut recovery_history_reviewed,
                                        );
                                    }
                                    message = run_request_notice(&status);
                                    prompt.clear();
                                    checking_request = false;
                                    input_mode = false;
                                }
                                Err(error) => message = format!("查询 run request 失败：{error}"),
                            }
                        }
                    } else if !can_submit_run(recovery_required, recovery_confirmed) {
                        message = "此 session 有 interrupted run；先按 h 检查历史并确认工作区/外部副作用，再退出输入并按 ! 明确确认；目前不会提交新 run。".to_owned();
                    } else if prompt.trim().is_empty() {
                        message = "prompt 不能为空。".to_owned();
                    } else {
                        let request_id = confirmed_replacement_id
                            .clone()
                            .unwrap_or_else(|| blora_types::SessionId::generate().to_string());
                        match client.submit_run(session_id, &request_id, &prompt, mock_run) {
                            Ok(receipt) => {
                                pending_request = Some((
                                    session_id.clone(),
                                    receipt.request_id.clone(),
                                    Instant::now(),
                                ));
                                if recovery_confirmed {
                                    recovery_required = false;
                                    recovery_confirmed = false;
                                    interrupted_request_id = None;
                                    confirmed_replacement_id = None;
                                    pending_recovery_replacement_id = None;
                                }
                                message = format!(
                                    "{} 已受理：{}",
                                    if mock_run { "Mock run" } else { "Run" },
                                    receipt.request_id
                                );
                                prompt.clear();
                                input_mode = false;
                            }
                            Err(error) => message = format!("提交失败：{error}"),
                        }
                    }
                }
                KeyCode::Backspace => {
                    prompt.pop();
                }
                KeyCode::Char(ch) => prompt.push(ch),
                _ => {}
            }
            continue;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                let Some((session_id, active, _)) = lease.as_ref() else {
                    break;
                };
                let session_id = session_id.clone();
                let client_id = active.client_id.clone();
                let active_work = client
                    .show_session(&session_id)
                    .map(|snapshot| session_is_busy(&snapshot))
                    .unwrap_or(true);
                let decision = if active_work {
                    message =
                        "正在退出：1 停止工作并退出  2 继续后台工作并退出  3 取消退出".to_owned();
                    terminal.draw(|frame| {
                        frame.render_widget(
                            Paragraph::new(message.clone())
                                .style(Style::default().fg(Color::Yellow))
                                .block(Block::default().title("确认退出").borders(Borders::ALL)),
                            frame.area(),
                        );
                    })?;
                    loop {
                        let renewal = lease.as_ref().and_then(|(session, current, renewed)| {
                            (renewed.elapsed()
                                >= Duration::from_secs((current.lease_seconds / 2).max(1)))
                            .then(|| (session.clone(), current.client_id.clone()))
                        });
                        if let Some((session, client_id)) = renewal {
                            match client.heartbeat(&session, &client_id) {
                                Ok(next) => {
                                    if let Some((_, current, renewed)) = lease.as_mut() {
                                        *current = next;
                                        *renewed = Instant::now();
                                    }
                                }
                                Err(error) => {
                                    message = format!("退出确认期间 lease 失效：{error}");
                                    lease.take();
                                    break "expired";
                                }
                            }
                        }
                        if event::poll(Duration::from_millis(250))?
                            && let Event::Key(choice) = event::read()?
                        {
                            if choice.kind != KeyEventKind::Press {
                                continue;
                            }
                            match choice.code {
                                KeyCode::Char('1') => break "stop",
                                KeyCode::Char('2') => break "continue",
                                KeyCode::Char('3') | KeyCode::Esc => break "cancel",
                                _ => {}
                            }
                        }
                    }
                } else {
                    "continue"
                };
                if decision == "expired" {
                    continue;
                }
                match client.exit_session(&session_id, &client_id, decision) {
                    Ok(result) if result["exit_cancelled"] == true => {
                        if let Some((_, _, renewed_at)) = &mut lease {
                            *renewed_at = Instant::now();
                        }
                        message = "已取消退出；lease 仍然有效。".to_owned();
                    }
                    Ok(_) => {
                        lease = None;
                        break;
                    }
                    Err(error) => {
                        message = format!("退出裁定失败，lease 保留：{error}");
                    }
                }
            }
            KeyCode::Up if selected > 0 => selected -= 1,
            KeyCode::Down if selected + 1 < sessions.len() => selected += 1,
            KeyCode::Char('f') if lease.is_none() && !sessions.is_empty() => {
                let source_id = sessions[selected].id.clone();
                match client.fork_session(&source_id) {
                    Ok(forked) => {
                        let forked_id = forked["id"].as_str().map(str::to_owned);
                        match (forked_id, list_sessions(&client)) {
                            (Some(forked_id), Ok(mut current)) => {
                                hydrate_previews(&client, &mut current);
                                if let Some(forked_index) =
                                    created_session_index(&current, &forked_id)
                                {
                                    sessions = current;
                                    selected = forked_index;
                                    search_cursor = None;
                                    search_query.clear();
                                    message = format!("已 fork 并选中新会话 {forked_id}。");
                                } else {
                                    message = format!(
                                        "已创建 fork {forked_id}，但刷新列表暂不可见；保留当前列表。"
                                    );
                                }
                            }
                            (None, _) => {
                                message = "fork 已提交，但响应缺少有效 session ID；保留当前列表。"
                                    .to_owned()
                            }
                            (Some(forked_id), Err(error)) => {
                                message =
                                    format!("fork {forked_id} 已创建，但刷新列表失败：{error}")
                            }
                        }
                    }
                    Err(error) => message = format!("fork 会话失败：{error}"),
                }
            }
            KeyCode::Char('u') if lease.is_none() && !sessions.is_empty() => {
                if sessions[selected].status.as_deref() != Some("archived") {
                    message = "当前 session 未归档，无需恢复。".to_owned();
                    continue;
                }
                let session_id = sessions[selected].id.clone();
                match client.resume_session(&session_id) {
                    Ok(_) => match list_sessions(&client) {
                        Ok(mut current) => {
                            hydrate_previews(&client, &mut current);
                            if let Some(index) = created_session_index(&current, &session_id) {
                                sessions = current;
                                selected = index;
                                message = format!("已恢复会话 {session_id}。");
                            } else {
                                message = format!(
                                    "会话 {session_id} 已恢复，但刷新列表暂不可见；保留当前列表。"
                                );
                            }
                        }
                        Err(error) => message = format!("会话已恢复，但刷新列表失败：{error}"),
                    },
                    Err(error) => message = format!("恢复会话失败：{error}"),
                }
            }
            KeyCode::Char('c') if lease.is_none() => {
                creating_session = true;
                prompt.clear();
                input_mode = true;
            }
            KeyCode::Char('M') if lease.is_some() => {
                let current_mode = lease.as_ref().and_then(|(session_id, _, _)| {
                    crate::session_actions::SessionModeBackend::session_mode(&client, session_id)
                        .ok()
                });
                let selected = current_mode
                    .and_then(|mode| {
                        crate::view::MODE_OPTIONS
                            .iter()
                            .position(|option| option.mode == mode)
                    })
                    .unwrap_or(0);
                mode_picker = Some(selected);
                message = "选择 session mode：↑/↓ 浏览，Enter 应用，Esc 取消。".to_owned();
            }
            KeyCode::Char('U') => {
                if let Some((activity, cached_at)) = usage_cache.as_ref()
                    && cached_at.elapsed() < Duration::from_secs(30)
                {
                    usage_view = Some((activity.clone(), 0, 0, 0));
                    message = "已打开缓存的用量统计。使用 ←/→ 切页、r 切换范围，R 刷新，Esc 返回。"
                        .to_owned();
                } else {
                    match crate::usage_backend::UsageActivityBackend::usage_activity(
                        &client, 100_000,
                    ) {
                        Ok(activity) => {
                            usage_cache = Some((activity.clone(), Instant::now()));
                            usage_view = Some((activity, 0, 0, 0));
                            message =
                                "用量统计已加载。使用 ←/→ 切页、r 切换范围，R 刷新，Esc 返回。"
                                    .to_owned();
                        }
                        Err(error) => message = format!("加载用量统计失败：{error}"),
                    }
                }
            }
            KeyCode::Char('/') if lease.is_none() => {
                search_mode = true;
                search_query.clear();
                search_cursor = None;
            }
            KeyCode::Char('n') if lease.is_none() && search_cursor.is_some() => {
                match crate::session_picker::SessionPickerBackend::session_search_page(
                    &client,
                    &search_query,
                    20,
                    search_cursor
                        .as_deref()
                        .map(|cursor| {
                            crate::session_picker::SearchCursor::Opaque(cursor.to_owned())
                        })
                        .as_ref(),
                ) {
                    Ok((hits, cursor)) => {
                        let next = search_rows(hits);
                        sessions.extend(next);
                        search_cursor = match cursor {
                            Some(crate::session_picker::SearchCursor::Opaque(cursor)) => {
                                Some(cursor)
                            }
                            _ => None,
                        };
                        message = format!("搜索结果累计 {} 项。", sessions.len());
                    }
                    Err(error) => message = format!("读取下一搜索页失败：{error}"),
                }
            }
            KeyCode::Char('R') => {
                if usage_cache
                    .as_ref()
                    .is_some_and(|(_, cached_at)| cached_at.elapsed() >= Duration::from_secs(30))
                {
                    usage_cache = None;
                }
                match list_sessions(&client) {
                    Ok(mut current) => {
                        hydrate_previews(&client, &mut current);
                        sessions = current;
                        search_cursor = None;
                        search_query.clear();
                        message = "会话列表已刷新。".to_owned();
                    }
                    Err(error) => message = format!("刷新失败：{error}"),
                }
            }
            KeyCode::Enter if !sessions.is_empty() => {
                let session_id = sessions[selected].id.clone();
                if let Some((old_id, old_lease, _)) = lease.as_ref() {
                    if old_id == &session_id {
                        match client.show_session(&session_id) {
                            Ok(snapshot) => {
                                let sequence = snapshot.last_sequence;
                                session_mode = Some(snapshot.mode.clone());
                                transcript_lines = projection_lines(
                                    &snapshot,
                                    terminal
                                        .size()
                                        .map(|size| size.width as usize)
                                        .unwrap_or(80),
                                );
                                event_cursor = Some((session_id.clone(), sequence, Instant::now()));
                                event_stream = Some((
                                    session_id.clone(),
                                    client.subscribe_events(session_id.clone(), sequence),
                                ));
                                restore_snapshot_recovery_state(
                                    &snapshot,
                                    &mut recovery_required,
                                    &mut recovery_confirmed,
                                    &mut interrupted_request_id,
                                    &mut confirmed_replacement_id,
                                    &mut recovery_history_reviewed,
                                );
                                message = interrupted_run_notice(&snapshot)
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| {
                                        format!("会话已刷新；SSE cursor={sequence}。")
                                    });
                            }
                            Err(error) => message = format!("刷新失败：{error}"),
                        }
                        continue;
                    }
                    let snapshot = match client.show_session(old_id) {
                        Ok(snapshot) => snapshot,
                        Err(error) => {
                            message = format!("无法确认当前 session 状态，已取消切换：{error}");
                            continue;
                        }
                    };
                    if session_is_busy(&snapshot) {
                        message =
                            "当前 session 仍有工作或状态未知；请先按 q 处理退出三选项，再切换 session。"
                                .to_owned();
                        continue;
                    }
                    match client.exit_session(old_id, &old_lease.client_id, "continue") {
                        Ok(result) if exit_released_lease(&result) => {}
                        Ok(_) => {
                            message = "服务端未释放当前 session lease，已取消切换。".to_owned();
                            continue;
                        }
                        Err(error) => {
                            message = format!("释放当前 session lease 失败，已取消切换：{error}");
                            continue;
                        }
                    }
                }
                lease = None;
                session_mode = None;
                mode_picker = None;
                file_browser = false;
                workspace_path.clear();
                workspace_entries.clear();
                workspace_selection = 0;
                file_preview = None;
                git_view = None;
                git_commit_mode = 0;
                git_commit_message.clear();
                git_changed_files.clear();
                git_sync_mode = 0;
                git_sync_direction = None;
                recovery_required = false;
                recovery_confirmed = false;
                interrupted_request_id = None;
                confirmed_replacement_id = None;
                pending_recovery_replacement_id = None;
                event_cursor = None;
                event_stream = None;
                transcript_lines.clear();
                pending_answer = None;
                pending_approval = None;
                pending_request = None;
                match client.connect_session(&session_id) {
                    Ok(new_lease) => {
                        lease = Some((session_id.clone(), new_lease, Instant::now()));
                        message = match client.show_session(&session_id) {
                            Ok(snapshot) => {
                                let sequence = snapshot.last_sequence;
                                session_mode = Some(snapshot.mode.clone());
                                transcript_lines = projection_lines(
                                    &snapshot,
                                    terminal
                                        .size()
                                        .map(|size| size.width as usize)
                                        .unwrap_or(80),
                                );
                                event_cursor = Some((session_id.clone(), sequence, Instant::now()));
                                event_stream = Some((
                                    session_id.clone(),
                                    client.subscribe_events(session_id.clone(), sequence),
                                ));
                                restore_snapshot_recovery_state(
                                    &snapshot,
                                    &mut recovery_required,
                                    &mut recovery_confirmed,
                                    &mut interrupted_request_id,
                                    &mut confirmed_replacement_id,
                                    &mut recovery_history_reviewed,
                                );
                                interrupted_run_notice(&snapshot)
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| {
                                        format!(
                                            "已附着 {}；SSE cursor={}。r=run，p=mock，a=审批，i=回答，s=steer，h=补历史，q=退出。",
                                            session_id, sequence
                                        )
                                    })
                            }
                            Err(error) => format!("lease 已建立，但读取快照失败：{error}"),
                        };
                    }
                    Err(error) => message = format!("附着失败：{error}"),
                }
            }
            KeyCode::Char('g') if lease.is_some() => {
                let Some((session_id, _, _)) = lease.as_ref() else {
                    continue;
                };
                let mut next_changed_files = Vec::new();
                let result = (|| -> Result<Vec<String>, DaemonClientError> {
                    let status = client.git_read(session_id, "status", None)?;
                    let files = client.git_read(session_id, "files", None)?;
                    let file_rows = files["files"].as_array().cloned().unwrap_or_default();
                    let visible_file_rows = file_rows.iter().take(40).collect::<Vec<_>>();
                    for file in &visible_file_rows {
                        for key in ["path", "old_path"] {
                            if let Some(path) = file[key].as_str()
                                && !next_changed_files.iter().any(|known| known == path)
                            {
                                next_changed_files.push(path.to_owned());
                            }
                        }
                    }
                    let diff = client.git_read(session_id, "diff", None)?;
                    let log = client.git_read(session_id, "log", None)?;
                    let mut lines = vec![
                        format!(
                            "Git branch: {}  clean={}",
                            status["branch"].as_str().unwrap_or("unknown"),
                            status["clean"].as_bool().unwrap_or(false)
                        ),
                        format!(
                            "Ahead {} · behind {} · added {} · removed {}",
                            status["ahead"].as_u64().unwrap_or(0),
                            status["behind"].as_u64().unwrap_or(0),
                            status["added"].as_u64().unwrap_or(0),
                            status["removed"].as_u64().unwrap_or(0)
                        ),
                        "Changed files:".to_owned(),
                    ];
                    if file_rows.is_empty() {
                        lines.push("(none)".to_owned());
                    } else {
                        for file in &visible_file_rows {
                            lines.push(format!(
                                "{} {}{}",
                                file["status"].as_str().unwrap_or("??"),
                                file["path"].as_str().unwrap_or("?"),
                                file["old_path"]
                                    .as_str()
                                    .map(|old| format!(" ← {old}"))
                                    .unwrap_or_default()
                            ));
                        }
                    }
                    if file_rows.len() > 40 {
                        lines.push(format!(
                            "… {} additional file entries hidden; commit will only include the displayed entries …",
                            file_rows.len() - 40
                        ));
                    }
                    lines.push("Diff:".to_owned());
                    let diff_lines = diff["diff"]
                        .as_str()
                        .unwrap_or("")
                        .lines()
                        .collect::<Vec<_>>();
                    lines.extend(diff_lines.iter().take(40).map(|line| (*line).to_owned()));
                    if diff_lines.len() > 40 {
                        lines.push("… diff truncated …".to_owned());
                    }
                    lines.push("Recent commits:".to_owned());
                    let log_lines = log["log"]
                        .as_str()
                        .unwrap_or("")
                        .lines()
                        .collect::<Vec<_>>();
                    lines.extend(log_lines.iter().take(20).map(|line| (*line).to_owned()));
                    if log_lines.len() > 20 {
                        lines.push("… log truncated …".to_owned());
                    }
                    Ok(lines)
                })();
                match result {
                    Ok(lines) => {
                        git_view = Some(lines);
                        git_changed_files = next_changed_files;
                        message = "Git status, changed files, diff and log. Press c to prepare a local commit.".to_owned();
                    }
                    Err(error) => message = format!("读取 Git 工作区失败：{error}"),
                }
            }
            KeyCode::Char('f') if lease.is_some() => {
                let Some((session_id, _, _)) = lease.as_ref() else {
                    continue;
                };
                match client.workspace_list(session_id, "") {
                    Ok(result) => {
                        workspace_entries = workspace_entry_names(&result);
                        workspace_path.clear();
                        workspace_selection = 0;
                        file_preview = None;
                        file_browser = true;
                        workspace_state = DaemonWorkspaceState {
                            version: 1,
                            ..DaemonWorkspaceState::default()
                        };
                        message = match client.session_editor_workspace(session_id) {
                            Ok(Some(raw)) => match serde_json::from_str::<DaemonWorkspaceState>(&raw) {
                                Ok(saved) if saved.version == 1 => {
                                    workspace_state = saved;
                                    "workspace 根目录（目录以 / 结尾）；已恢复文件位置。".to_owned()
                                }
                                Ok(_) => "editor workspace state version unsupported; position restore skipped".to_owned(),
                                Err(error) => format!("editor workspace state malformed; restore skipped: {error}"),
                            },
                            Ok(None) => "workspace 根目录（目录以 / 结尾）。".to_owned(),
                            Err(error) => format!("workspace 已打开，但 editor state 读取失败：{error}"),
                        };
                    }
                    Err(error) => message = format!("读取 workspace 失败：{error}"),
                }
            }
            KeyCode::Char('u') if lease.is_some() => {
                checking_request = true;
                prompt.clear();
                input_mode = true;
            }
            KeyCode::Char('!') if lease.is_some() && recovery_required => {
                if !can_acknowledge_recovery_review(
                    recovery_required,
                    recovery_history_reviewed,
                    recovery_confirmed,
                ) {
                    message =
                        "请先按 h 补放并检查 canonical history；若发现序号缺口，将保持禁止恢复。"
                            .to_owned();
                    continue;
                }
                if interrupted_request_id.is_none() {
                    message = "缺少 interrupted request ID，无法记录恢复确认。".to_owned();
                    continue;
                }
                recovery_checklist_pending = true;
                message = "请确认已逐项检查：1 canonical history；2 recorded tool evidence（仅事件，不代表副作用）；3 workspace changes；4 affected external systems。按 y 将这些项目作为你的声明写入审计事件，按 n/Esc 取消；这不证明副作用安全。".to_owned();
            }
            KeyCode::Char('h') if lease.is_some() => {
                let (session_id, _, _) = lease.as_ref().unwrap();
                let Some(cursor_state) = event_cursor.as_mut() else {
                    message = "session history cursor 尚未初始化，请重新附着。".to_owned();
                    continue;
                };
                if recovery_required && !recovery_history_reviewed {
                    cursor_state.1 = 0;
                    transcript_lines.clear();
                }
                let mut loaded = 0usize;
                let mut gap = false;
                let mut history_complete = false;
                loop {
                    match client.event_page(session_id, cursor_state.1, 200) {
                        Ok(page) => {
                            if let Some(first) = page.events.first().map(|event| event.sequence)
                                && first != cursor_state.1.saturating_add(1)
                            {
                                gap = true;
                            }
                            for item in &page.events {
                                let sequence = item.sequence;
                                if sequence <= cursor_state.1 {
                                    continue;
                                }
                                cursor_state.1 = sequence;
                                loaded += 1;
                                transcript_lines.push(ratatui::text::Line::raw(event_display_line(
                                    sequence,
                                    &serde_json::json!({"type":item.event_type,"payload":item.payload}),
                                )));
                            }
                            if !page.has_more || page.next_after == page.after {
                                history_complete = true;
                                break;
                            }
                        }
                        Err(DaemonClientError::Http { status: 409, .. }) => {
                            message = "daemon 报告状态冲突，请刷新会话。".to_owned();
                            break;
                        }
                        Err(error) => {
                            message = format!("读取事件失败：{error}");
                            break;
                        }
                    }
                }
                if message.starts_with("读取事件失败") || message.contains("状态冲突") {
                    if recovery_required {
                        recovery_history_reviewed = false;
                    }
                    continue;
                }
                if !history_complete {
                    if recovery_required {
                        recovery_history_reviewed = false;
                    }
                    message = "history 分页未能完整前进，不能确认恢复核对清单。".to_owned();
                    continue;
                }
                event_stream = Some((
                    session_id.clone(),
                    client.subscribe_events(session_id.clone(), cursor_state.1),
                ));
                if recovery_required {
                    recovery_history_reviewed =
                        recovery_history_is_reviewable(history_complete, gap);
                }
                message = format!(
                    "已从 canonical history 补入 {loaded} 项事件，cursor={}{}{}；SSE 已续接。",
                    cursor_state.1,
                    if gap { "；检测到序号缺口" } else { "" },
                    if recovery_required && gap {
                        "；历史不完整，不能确认恢复"
                    } else {
                        ""
                    }
                );
            }
            KeyCode::Char('a') if lease.is_some() => {
                let (session_id, _, _) = lease.as_ref().unwrap();
                match client.pending_approvals(session_id) {
                    Ok(approvals) if approvals.is_empty() => {
                        message = "当前 session 没有待处理的审批。".to_owned();
                    }
                    Ok(approvals) => {
                        let approval = &approvals[0];
                        pending_approval = approval["id"].as_str().map(str::to_owned);
                        message = format!(
                            "审批请求：{}；按 y 批准，n 拒绝。",
                            approval["summary"].as_str().unwrap_or("tool request")
                        );
                    }
                    Err(error) => message = format!("读取审批失败：{error}"),
                }
            }
            KeyCode::Char('y' | 'n') if pending_approval.is_some() => {
                let approval_id = pending_approval.take().unwrap();
                match crate::approval_backend::ApprovalBackend::resolve_approval(
                    &client,
                    &approval_id,
                    key.code == KeyCode::Char('y'),
                ) {
                    Ok(_) => {
                        message = if key.code == KeyCode::Char('y') {
                            "审批已批准。".to_owned()
                        } else {
                            "审批已拒绝。".to_owned()
                        }
                    }
                    Err(error) => message = format!("审批处理失败：{error}"),
                }
            }
            KeyCode::Char('i') if lease.is_some() => {
                let (session_id, _, _) = lease.as_ref().unwrap();
                match client.show_session(session_id) {
                    Ok(snapshot) => {
                        if let Some((request_id, question)) =
                            pending_input_fields(snapshot.pending_input.as_ref())
                        {
                            pending_answer = Some(request_id.to_owned());
                            message =
                                format!("用户问题：{question}；输入回答后按 Enter（空回答关闭）。");
                            prompt.clear();
                            input_mode = true;
                        } else {
                            message = "当前 session 没有等待用户回答的问题。".to_owned();
                        }
                    }
                    Err(error) => message = format!("读取用户问题失败：{error}"),
                }
            }
            KeyCode::Char('s') if lease.is_some() => {
                steer_mode = true;
                prompt.clear();
                input_mode = true;
            }
            KeyCode::Char('a') if lease.is_some() => {
                let (session_id, _, _) = lease.as_ref().unwrap();
                match client.pending_approvals(session_id) {
                    Ok(approvals) if approvals.is_empty() => {
                        pending_approval = None;
                        message = "当前 session 没有待处理审批。".to_owned();
                    }
                    Ok(approvals) => {
                        let approval = &approvals[0];
                        pending_approval = approval["id"].as_str().map(str::to_owned);
                        message = format!(
                            "审批：{}；按 y 批准，n 拒绝。",
                            approval["summary"].as_str().unwrap_or("tool request")
                        );
                    }
                    Err(error) => message = format!("读取审批失败：{error}"),
                }
            }
            KeyCode::Char('y' | 'n') if pending_approval.is_some() => {
                let approval_id = pending_approval.take().unwrap();
                let allow = key.code == KeyCode::Char('y');
                match crate::approval_backend::ApprovalBackend::resolve_approval(
                    &client,
                    &approval_id,
                    allow,
                ) {
                    Ok(_) => {
                        message = if allow {
                            "审批已批准。".to_owned()
                        } else {
                            "审批已拒绝。".to_owned()
                        };
                    }
                    Err(error) => message = format!("审批处理失败：{error}"),
                }
            }
            KeyCode::Char('i') if lease.is_some() => {
                let (session_id, _, _) = lease.as_ref().unwrap();
                match client.show_session(session_id) {
                    Ok(snapshot) => {
                        if let Some((request_id, question)) =
                            pending_input_fields(snapshot.pending_input.as_ref())
                        {
                            pending_answer = Some(request_id.to_owned());
                            prompt.clear();
                            input_mode = true;
                            message = format!("问题：{question}。输入答案并按 Enter；留空可关闭。");
                        } else {
                            message = "当前 session 没有等待回答的问题。".to_owned();
                        }
                    }
                    Err(error) => message = format!("读取问题失败：{error}"),
                }
            }
            KeyCode::Char('s') if lease.is_some() => {
                steer_mode = true;
                pending_answer = None;
                prompt.clear();
                input_mode = true;
            }
            KeyCode::Char('p') if lease.is_some() && pending_request.is_none() => {
                steer_mode = false;
                mock_run = true;
                pending_answer = None;
                input_mode = true;
                prompt.clear();
            }
            KeyCode::Char('r') if lease.is_some() && pending_request.is_none() => {
                steer_mode = false;
                mock_run = false;
                pending_answer = None;
                input_mode = true;
                prompt.clear();
            }
            _ => {}
        }
    }
    if let Some((session_id, active, _)) = lease {
        let _ = client.leave(&session_id, &active.client_id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_snapshot(value: Value) -> SessionSnapshot {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn recovery_ack_retry_reuses_replacement_request_id() {
        let mut pending = None;
        let first = recovery_replacement_request_id(&mut pending).to_owned();
        assert_eq!(recovery_replacement_request_id(&mut pending), first);
        pending = None;
        assert_ne!(recovery_replacement_request_id(&mut pending), first);
    }

    #[test]
    fn session_snapshot_and_pending_input_fail_closed_on_malformed_fields() {
        assert!(pending_input_fields(None).is_none());
        assert!(pending_input_fields(Some(&serde_json::json!({"request_id":"ask_1"}))).is_none());
        assert_eq!(
            pending_input_fields(Some(&serde_json::json!({
                "request_id":"ask_1",
                "question":"Ship it?"
            }))),
            Some(("ask_1", "Ship it?"))
        );
        assert!(
            serde_json::from_value::<SessionSnapshot>(serde_json::json!({
                "id":"ses_test",
                "workspace_path":"/workspace",
                "mode":"code",
                "last_sequence":0
            }))
            .is_err()
        );
    }

    #[test]
    fn daemon_editor_only_builds_viewport_rows_around_the_cursor() {
        let contents = "first\n\n第三行\nfourth\n";
        let mut document = DaemonDocument {
            path: "test.txt".into(),
            contents: contents.into(),
            original: contents.into(),
            revision: String::new(),
            cursor: contents.find('三').unwrap(),
        };
        assert_eq!(
            document.visible_lines(2).collect::<Vec<_>>(),
            [("", false), ("第三行", true)]
        );
        assert_eq!(document.visible_lines(0).count(), 0);
        document.cursor = contents.len();
        assert_eq!(
            document.visible_lines(2).collect::<Vec<_>>(),
            [("fourth", false), ("", true)]
        );
        document.cursor = 0;
        assert_eq!(
            document.visible_lines(2).collect::<Vec<_>>(),
            [("first", true), ("", false)]
        );
    }

    #[test]
    fn daemon_document_editing_preserves_utf8_cursor_boundaries() {
        let mut document = DaemonDocument {
            path: "edit.txt".to_owned(),
            contents: "a🙂b".to_owned(),
            original: "a🙂b".to_owned(),
            revision: "revision".to_owned(),
            cursor: 1,
        };
        document.move_cursor_right();
        document.insert("中");
        assert_eq!(document.contents, "a🙂中b");
        assert_eq!(&document.contents[document.cursor..], "b");
        document.backspace();
        assert_eq!(document.contents, "a🙂b");
        document.delete();
        assert_eq!(document.contents, "a🙂");
        assert!(document.dirty());
    }

    #[test]
    fn typed_session_rows_preserve_lifecycle_preview_and_search_context() {
        let mut row = ViewerSessionRow {
            id: "ses_typed".to_owned(),
            title: Some("typed session".to_owned()),
            status: Some("archived".to_owned()),
            run_status: Some("running".to_owned()),
            last_sequence: 12,
            preview: None,
            search_context: None,
        };
        assert_eq!(row.displayed_status(), "archived");
        row.status = Some("active".to_owned());
        assert_eq!(row.displayed_status(), "running");
        row.run_status = Some("completed".to_owned());
        row.preview = Some("last assistant preview".to_owned());
        assert_eq!(row.displayed_preview(), "last assistant preview");
        row.status = Some("active".to_owned());
        assert_eq!(row.displayed_status(), "completed");

        let search_rows = search_rows(vec![blora_storage::SearchMatch {
            session_id: "ses_search".to_owned(),
            title: Some("matched session".to_owned()),
            kind: "user".to_owned(),
            at: "2026-11-26T01:00:00Z".to_owned(),
            snippet: "matching text".to_owned(),
        }]);
        let [search_row] = search_rows.as_slice() else {
            panic!("one search hit produces one typed row");
        };
        assert_eq!(search_row.id, "ses_search");
        assert_eq!(search_row.displayed_status(), "搜索命中");
        assert_eq!(search_row.displayed_preview(), "user: matching text");
    }

    #[test]
    fn workspace_browser_hides_git_metadata_entries() {
        let response = serde_json::json!({"entries":[".git/", "src/", "README.md"]});
        assert_eq!(workspace_entry_names(&response), vec!["src/", "README.md"]);
    }

    #[test]
    fn transcript_projection_shows_safe_tool_and_question_details() {
        let snapshot = decode_snapshot(serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":2,
            "run_status":"idle",
            "transcript": [
                {
                    "kind": "tools",
                    "text": "read_file completed",
                    "details": {
                        "type": "tools",
                        "calls": [{"name":"read_file","status":"completed","arguments":"secret path","output":"secret content"}]
                    }
                },
                {
                    "kind": "question.pending",
                    "text": "Ship it?",
                    "details": {"type":"question","options":["Yes","No"],"status":"pending"}
                }
            ]
        }));
        let lines = projection_lines(&snapshot, 80)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(lines.join("\n").contains("read_file (completed)"));
        assert!(
            lines
                .join("\n")
                .contains("question (pending; Yes / No): Ship it?")
        );
        assert!(lines.iter().all(|line| !line.contains("secret")));
    }

    #[test]
    fn recovery_ack_event_is_rendered_as_a_persistent_review_record() {
        let event = serde_json::json!({
            "type":"run.recovery.acknowledged",
            "payload":{
                "request_id":"req_interrupted",
                "replacement_request_id":"req_new",
                "side_effects_verified":false,
                "history_reviewed":true,
                "tool_evidence_reviewed":true,
                "workspace_reviewed":true,
                "external_systems_reviewed":true
            }
        });
        let line = event_display_line(42, &event);
        assert!(line.contains("history=true tools=true workspace=true external_systems=true"));
        assert!(line.contains("req_interrupted → req_new"));
        assert!(line.contains("side_effects_verified=false"));
        assert!(line.contains("不证明副作用安全"));
    }

    #[test]
    fn recovery_state_is_restored_from_session_snapshot_after_viewer_restart() {
        let snapshot = decode_snapshot(serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":0,
            "run_status":"interrupted",
            "interrupted_request_id":"req_interrupted",
            "recovery_replacement_request_id":"req_replacement"
        }));
        let mut required = false;
        let mut confirmed = false;
        let mut interrupted_id = None;
        let mut replacement_id = None;
        let mut history_reviewed = false;
        restore_snapshot_recovery_state(
            &snapshot,
            &mut required,
            &mut confirmed,
            &mut interrupted_id,
            &mut replacement_id,
            &mut history_reviewed,
        );
        assert!(required);
        assert!(confirmed);
        assert!(history_reviewed);
        assert_eq!(interrupted_id.as_deref(), Some("req_interrupted"));
        assert_eq!(replacement_id.as_deref(), Some("req_replacement"));
        assert!(can_submit_run(required, confirmed));

        let mut required = false;
        let mut confirmed = false;
        let mut interrupted_id = None;
        let mut replacement_id = None;
        let mut history_reviewed = true;
        restore_snapshot_recovery_state(
            &decode_snapshot(serde_json::json!({
                "id":"ses_test",
                "title":"test",
                "workspace_path":"/workspace",
                "mode":"code",
                "status":"active",
                "last_sequence":0,
                "run_status":"interrupted",
                "interrupted_request_id":"req_unreviewed"
            })),
            &mut required,
            &mut confirmed,
            &mut interrupted_id,
            &mut replacement_id,
            &mut history_reviewed,
        );
        assert!(required);
        assert!(!confirmed);
        assert!(!history_reviewed);
        assert!(!can_submit_run(required, confirmed));
    }

    #[test]
    fn recovery_history_gate_requires_complete_gap_free_pages() {
        assert!(recovery_history_is_reviewable(true, false));
        assert!(!recovery_history_is_reviewable(true, true));
        assert!(!recovery_history_is_reviewable(false, false));
        assert!(!recovery_history_is_reviewable(false, true));
    }

    #[test]
    fn recovery_ack_requires_history_review_and_no_prior_ack() {
        assert!(!can_acknowledge_recovery_review(true, false, false));
        assert!(can_acknowledge_recovery_review(true, true, false));
        assert!(!can_acknowledge_recovery_review(true, true, true));
        assert!(!can_acknowledge_recovery_review(false, true, false));
    }

    #[test]
    fn interrupted_session_requires_acknowledgement_before_new_run() {
        assert!(can_submit_run(false, false));
        assert!(!can_submit_run(true, false));
        assert!(can_submit_run(true, true));
    }

    #[test]
    fn run_request_notice_distinguishes_interrupted_from_terminal_status() {
        let interrupted = crate::daemon_client::RunRequestStatus {
            session_id: "ses_x".to_owned(),
            request_id: "req_old".to_owned(),
            status: "interrupted".to_owned(),
            run_id: None,
            recovery_replacement_request_id: None,
            recovery_guidance: Some(crate::daemon_client::RecoveryGuidance {
                outcome: "unknown".to_owned(),
                automatic_replay: false,
                checks: vec![
                    "history and tools".to_owned(),
                    "workspace changes".to_owned(),
                ],
                next_step: "only after user decision, submit a new request ID".to_owned(),
                recorded_tools: Vec::new(),
            }),
        };
        let notice = run_request_notice(&interrupted);
        assert!(notice.contains("结果及副作用未知"));
        assert!(notice.contains("RunId: unknown"));
        assert!(notice.contains("history and tools"));
        assert!(notice.contains("automatic_replay=false"));
        assert!(notice.contains("only after user decision"));

        let completed = crate::daemon_client::RunRequestStatus {
            session_id: "ses_x".to_owned(),
            request_id: "req_done".to_owned(),
            status: "succeeded".to_owned(),
            run_id: Some("run_x".to_owned()),
            recovery_replacement_request_id: None,
            recovery_guidance: None,
        };
        assert_eq!(
            run_request_notice(&completed),
            "request req_done: succeeded (RunId: run_x)."
        );
    }

    #[test]
    fn interrupted_run_notice_warns_about_unknown_side_effects() {
        let notice = interrupted_run_notice(&decode_snapshot(serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":0,
            "run_status":"interrupted"
        })))
        .expect("interrupted run notice");
        assert!(notice.contains("副作用结果未知"));
        assert!(notice.contains("不会自动恢复"));
        assert!(
            interrupted_run_notice(&decode_snapshot(serde_json::json!({
                "id":"ses_test",
                "title":"test",
                "workspace_path":"/workspace",
                "mode":"code",
                "status":"active",
                "last_sequence":0,
                "run_status":"succeeded"
            })))
            .is_none()
        );
    }

    #[test]
    fn lease_switch_requires_explicit_exit_release_confirmation() {
        assert!(exit_released_lease(
            &serde_json::json!({"exit_cancelled":false})
        ));
        assert!(!exit_released_lease(
            &serde_json::json!({"exit_cancelled":true})
        ));
        assert!(!exit_released_lease(&serde_json::json!({})));
        assert!(!exit_released_lease(
            &serde_json::json!({"exit_cancelled":"false"})
        ));
    }

    #[test]
    fn unknown_session_status_is_treated_as_busy_for_switching() {
        let make = |status: Option<&str>| {
            let mut value = serde_json::json!({
                "id":"ses_test",
                "title":"test",
                "workspace_path":"/workspace",
                "mode":"code",
                "status":"active",
                "last_sequence":0
            });
            if let Some(status) = status {
                value["run_status"] = serde_json::json!(status);
            }
            decode_snapshot(value)
        };
        assert!(!session_is_busy(&make(Some("idle"))));
        assert!(session_is_busy(&make(Some("running"))));
        assert!(session_is_busy(&make(Some("waiting_approval"))));
        assert!(!session_is_busy(&make(None)));
        assert!(session_is_busy(&make(Some("future_unknown_status"))));
    }

    #[test]
    fn malformed_session_snapshot_is_rejected_by_typed_decoder() {
        let missing_lifecycle_status = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "last_sequence":0,
            "run_status":"idle"
        });
        assert!(serde_json::from_value::<SessionSnapshot>(missing_lifecycle_status).is_err());

        let missing_workspace = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "mode":"code",
            "status":"active",
            "last_sequence":0,
            "run_status":"idle"
        });
        assert!(serde_json::from_value::<SessionSnapshot>(missing_workspace).is_err());

        let malformed_transcript = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":1,
            "run_status":"idle",
            "transcript":[{"text":"message"}]
        });
        assert!(serde_json::from_value::<SessionSnapshot>(malformed_transcript).is_err());
    }

    #[test]
    fn created_session_selection_never_falls_back_to_an_unrelated_session() {
        let sessions = vec![
            ViewerSessionRow {
                id: "ses_old".to_owned(),
                title: None,
                status: Some("active".to_owned()),
                run_status: None,
                last_sequence: 0,
                preview: None,
                search_context: None,
            },
            ViewerSessionRow {
                id: "ses_created".to_owned(),
                title: None,
                status: Some("active".to_owned()),
                run_status: None,
                last_sequence: 0,
                preview: None,
                search_context: None,
            },
        ];
        assert_eq!(created_session_index(&sessions, "ses_created"), Some(1));
        assert_eq!(created_session_index(&sessions, "ses_missing"), None);
    }
}

#[allow(dead_code)]
fn _format_notice(message: &str) -> Line<'static> {
    Line::from(vec![Span::styled(
        message.to_owned(),
        Style::default().fg(Color::Yellow),
    )])
}
