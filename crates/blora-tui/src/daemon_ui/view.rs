// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Safe display formatting for daemon event and run status records.

use super::editor::{DaemonDocument, DaemonFilePreview};
pub(super) use super::presentation::run_request_notice;
use super::presentation::{InputState, PageState, input_text, input_title, page_title};
use super::sessions::ViewerSessionRow;
use super::state::show_transcript;
use super::usage_view::{UsageViewState, daemon_usage_lines};
use crate::daemon_client::SessionSnapshot;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
use serde_json::Value;

pub(super) struct DaemonViewState<'a> {
    pub selected: usize,
    pub sessions: &'a [ViewerSessionRow],
    pub lease_open: bool,
    pub mode_picker: Option<usize>,
    pub session_mode: Option<&'a str>,
    pub usage_view: Option<&'a UsageViewState>,
    pub git_view: Option<&'a [String]>,
    pub git_sync_mode: u8,
    pub git_commit_mode: u8,
    pub file_document: Option<&'a DaemonDocument>,
    pub file_browser: bool,
    pub file_preview: Option<&'a DaemonFilePreview>,
    pub workspace_entries: &'a [String],
    pub workspace_selection: usize,
    pub transcript_lines: &'a [Line<'static>],
    pub transcript_blocks: &'a [crate::view::AssistantBlock],
    pub transcript_reveal: Option<&'a crate::view::RevealState>,
    pub transcript_session: &'a str,
    pub search_mode: bool,
    pub input_mode: bool,
    pub creating_session: bool,
    pub checking_request: bool,
    pub pending_answer: bool,
    pub steer_mode: bool,
    pub search_query: &'a str,
    pub prompt: &'a str,
    pub message: &'a str,
}

pub(super) fn draw_page_with_content(
    frame: &mut ratatui::Frame<'_>,
    state: &DaemonViewState<'_>,
    mut animation: Option<&mut crate::view::ContentAnimation>,
    reduce_motion: bool,
    now: std::time::Instant,
) {
    let area = frame.area();
    let input_height = area.height.min(3);
    let chunks = [
        ratatui::layout::Rect::new(
            area.x,
            area.y,
            area.width,
            area.height.saturating_sub(input_height),
        ),
        ratatui::layout::Rect::new(
            area.x,
            area.bottom().saturating_sub(input_height),
            area.width,
            input_height,
        ),
    ];
    let show_transcript = show_transcript(
        state.lease_open,
        state.mode_picker.is_some(),
        state.usage_view.is_some(),
        state.git_view.is_some(),
        state.file_document.is_some(),
        state.file_browser,
    );
    let items = if show_transcript {
        Vec::new()
    } else if let Some(selected_mode) = state.mode_picker {
        crate::view::MODE_OPTIONS
            .iter()
            .enumerate()
            .map(|(index, option)| {
                let marker = if state.session_mode == Some(option.mode.as_str()) {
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
    } else if let Some((activity, page, range, scroll)) = state.usage_view {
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
        .collect()
    } else if let Some(lines) = state.git_view {
        lines.iter().cloned().map(ListItem::new).collect()
    } else if let Some(document) = state.file_document {
        document
            .visible_lines(chunks[0].height.saturating_sub(2) as usize)
            .map(|(line, has_cursor)| {
                if has_cursor {
                    ListItem::new(format!("{line}  ◀"))
                } else {
                    ListItem::new(line)
                }
            })
            .collect()
    } else if state.file_browser {
        if let Some(preview) = state.file_preview {
            std::iter::once(ListItem::new(format!(
                "{}  [e 编辑 · Enter 返回]",
                preview.path
            )))
            .chain(preview.lines.iter().cloned().map(ListItem::new))
            .collect()
        } else {
            state
                .workspace_entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    ListItem::new(entry.clone()).style(if index == state.workspace_selection {
                        Style::default().fg(Color::Black).bg(Color::Cyan)
                    } else {
                        Style::default()
                    })
                })
                .collect()
        }
    } else {
        state
            .sessions
            .iter()
            .enumerate()
            .map(|(index, session)| {
                let title = session.title.as_deref().unwrap_or("(无标题)");
                let snippet = session.displayed_preview();
                let line = if snippet.is_empty() {
                    format!("{title}  {}  {}", session.displayed_status(), session.id)
                } else {
                    format!("{title}  {snippet}  {}", session.id)
                };
                ListItem::new(line).style(if index == state.selected {
                    Style::default().fg(Color::Black).bg(Color::Cyan)
                } else {
                    Style::default()
                })
            })
            .collect()
    };
    let selected_session_archived = state
        .sessions
        .get(state.selected)
        .is_some_and(|session| session.status.as_deref() == Some("archived"));
    let title = page_title(&PageState {
        mode_picker: state.mode_picker.is_some(),
        usage_view: state.usage_view.is_some(),
        file_document: state.file_document.is_some(),
        git_sync_mode: state.git_sync_mode,
        git_commit_mode: state.git_commit_mode,
        git_view: state.git_view.is_some(),
        file_browser: state.file_browser,
        session_attached: state.lease_open,
        search_mode: state.search_mode,
        selected_session_archived,
    });
    if show_transcript {
        let inner = ratatui::layout::Rect::new(
            chunks[0].x.saturating_add(1),
            chunks[0].y.saturating_add(1),
            chunks[0].width.saturating_sub(2),
            chunks[0].height.saturating_sub(2),
        );
        frame.render_widget(
            Block::default().title(title).borders(Borders::ALL),
            chunks[0],
        );
        let theme = crate::theme::Theme::current();
        if let Some(reveal) = state.transcript_reveal {
            if reveal.reveal_active_for(state.transcript_session, now) {
                render_reveal_window(
                    frame,
                    inner,
                    state.transcript_lines,
                    &state.transcript_blocks,
                    reveal,
                    state.transcript_session,
                    &theme,
                    now,
                    reduce_motion,
                );
            } else {
                crate::conversation::render_readonly_lines(
                    frame,
                    inner,
                    state.transcript_lines,
                    0,
                    None,
                    &theme,
                );
            }
        } else {
            crate::conversation::render_readonly_lines(
                frame,
                inner,
                state.transcript_lines,
                0,
                None,
                &theme,
            );
        }
    } else {
        frame.render_widget(
            List::new(items).block(Block::default().title(title).borders(Borders::ALL)),
            chunks[0],
        );
    }
    let input_state = InputState {
        usage_page: state.usage_view.map(|(_, page, _, _)| *page),
        usage_range: state.usage_view.map_or(0, |(_, _, range, _)| *range),
        search_mode: state.search_mode,
        input_mode: state.input_mode,
        git_commit_mode: state.git_commit_mode,
        creating_session: state.creating_session,
        checking_request: state.checking_request,
        pending_answer: state.pending_answer,
        steer_mode: state.steer_mode,
    };
    frame.render_widget(
        Paragraph::new(input_text(
            &input_state,
            state.search_query,
            state.prompt,
            state.message,
        ))
        .block(Block::default().borders(Borders::ALL).title(input_title(
            state.usage_view.is_some(),
            state.search_mode,
            state.input_mode,
        ))),
        chunks[1],
    );
    if let Some(animation) = animation.as_deref_mut() {
        let transcript_region = show_transcript
            .then(|| {
                ratatui::layout::Rect::new(
                    chunks[0].x.saturating_add(1),
                    chunks[0].y.saturating_add(1),
                    chunks[0].width.saturating_sub(2),
                    chunks[0].height.saturating_sub(2),
                )
            })
            .filter(|rect| !rect.is_empty());
        animation.set_intro_regions(crate::view::IntroRegions {
            sidebar: None,
            header: ratatui::layout::Rect::default(),
            transcript: transcript_region.unwrap_or_default(),
            middle: None,
            composer: chunks[1],
            status: ratatui::layout::Rect::default(),
            hints: ratatui::layout::Rect::default(),
            right_panel: None,
        });
        animation.sync_session_intros(
            &[crate::view::SessionIntroTarget {
                id: state.transcript_session,
                region: transcript_region,
            }],
            now,
            reduce_motion,
        );
        animation.present(frame, now, reduce_motion);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_keeps_empty_session_page_drawable() {
        let backend = ratatui::backend::TestBackend::new(40, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                draw_page_with_content(
                    frame,
                    &DaemonViewState {
                        selected: 0,
                        sessions: &[],
                        lease_open: false,
                        mode_picker: None,
                        session_mode: None,
                        usage_view: None,
                        git_view: None,
                        git_sync_mode: 0,
                        git_commit_mode: 0,
                        file_document: None,
                        file_browser: false,
                        file_preview: None,
                        workspace_entries: &[],
                        workspace_selection: 0,
                        transcript_lines: &[],
                        transcript_blocks: &[],
                        transcript_reveal: None,
                        transcript_session: "",
                        search_mode: false,
                        input_mode: false,
                        creating_session: false,
                        checking_request: false,
                        pending_answer: false,
                        steer_mode: false,
                        search_query: "",
                        prompt: "",
                        message: "empty",
                    },
                    None,
                    false,
                    std::time::Instant::now(),
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        assert!(buffer.content().iter().any(|cell| cell.symbol() == "e"));
    }
}

pub(super) fn session_projection_transcript(
    snapshot: &SessionSnapshot,
    width: usize,
) -> (Vec<Line<'static>>, Vec<crate::view::AssistantBlock>) {
    session_projection_lines_with_state(snapshot, width, None, false)
}

fn reveal_render_lines(
    lines: &[Line<'static>],
    blocks: &[crate::view::AssistantBlock],
    reveal: &crate::view::RevealState,
    session_id: &str,
    _width: usize,
    _theme: &crate::theme::Theme,
    now: std::time::Instant,
    reduce_motion: bool,
) -> Vec<Line<'static>> {
    if blocks.is_empty() || reduce_motion || !reveal.reveal_active_for(session_id, now) {
        return lines.to_vec();
    }
    let mut source = lines.to_vec();
    let counts = reveal.counts(session_id, blocks, now, reduce_motion);
    for (block, count) in blocks.iter().zip(counts) {
        let Some(visible) = count else {
            continue;
        };
        let mut remaining = visible;
        let start = block.body_start_line.min(source.len());
        let end = block.end_line.min(source.len());
        for line in &mut source[start..end] {
            let consumed = crate::view::conceal_line_consume(line, block.body_column, remaining);
            remaining = remaining.saturating_sub(consumed);
        }
    }
    source
}

#[allow(clippy::too_many_arguments)]
fn render_reveal_window(
    frame: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    lines: &[Line<'static>],
    blocks: &[crate::view::AssistantBlock],
    reveal: &crate::view::RevealState,
    session_id: &str,
    theme: &crate::theme::Theme,
    now: std::time::Instant,
    reduce_motion: bool,
) {
    let height = area.height as usize;
    let base_style = theme.base();
    let buffer = frame.buffer_mut();
    buffer.set_style(area, base_style);
    if height == 0 || lines.is_empty() || area.width == 0 {
        return;
    }
    let (start, end) = crate::view::window_bounds(lines.len(), height, 0);
    let mut visible = lines[start..end].to_vec();
    if !reduce_motion && reveal.reveal_active_for(session_id, now) {
        for block in blocks
            .iter()
            .filter(|block| block.body_start_line < end && block.end_line > start)
        {
            let Some(mut remaining) = reveal.visible_count_for(block, now) else {
                continue;
            };
            let block_start = block.body_start_line;
            let block_end = block.end_line.min(lines.len());
            let visible_start = block_start.max(start);
            if visible_start > block_start {
                for line in &lines[block_start..visible_start] {
                    remaining = remaining.saturating_sub(crate::view::line_visible_graphemes(
                        line,
                        block.body_column,
                    ));
                }
            }
            let row_start = visible_start - start;
            let row_end = block_end.min(end) - start;
            for line in &mut visible[row_start..row_end] {
                let consumed =
                    crate::view::conceal_line_consume(line, block.body_column, remaining);
                remaining = remaining.saturating_sub(consumed);
            }
        }
    }
    for (row, line) in visible.iter().enumerate() {
        let line_area = ratatui::layout::Rect::new(area.x, area.y + row as u16, area.width, 1);
        let line_style = base_style.patch(line.style);
        crate::view::render_line_to_buffer(line, line_area, buffer, line_style);
    }
}

pub(super) fn session_projection_lines_with_state(
    snapshot: &SessionSnapshot,
    width: usize,
    mut reveal: Option<&mut crate::view::RevealState>,
    reduce_motion: bool,
) -> (Vec<Line<'static>>, Vec<crate::view::AssistantBlock>) {
    let display = crate::session_snapshot_view::SessionDisplaySnapshot::from_daemon(snapshot);
    match reveal.as_deref_mut() {
        Some(reveal) => display.transcript_lines_with_reveal_metadata(
            width,
            &crate::theme::Theme::current(),
            reveal,
            reduce_motion,
        ),
        None => {
            display.transcript_ratatui_lines_with_metadata(width, &crate::theme::Theme::current())
        }
    }
}

pub(super) fn event_display_line(sequence: u64, event: &Value) -> String {
    event_display_line_fields(
        sequence,
        event["type"].as_str().unwrap_or("event"),
        &event["payload"],
    )
}

pub(super) fn event_display_line_fields(sequence: u64, kind: &str, payload: &Value) -> String {
    if kind == "run.recovery.acknowledged" {
        return format!(
            "[{sequence}] 用户声明已检查 history={} tools={} workspace={} external_systems={}；request {} → {}（side_effects_verified={}；该声明不证明副作用安全）",
            payload["history_reviewed"].as_bool().unwrap_or(false),
            payload["tool_evidence_reviewed"].as_bool().unwrap_or(false),
            payload["workspace_reviewed"].as_bool().unwrap_or(false),
            payload["external_systems_reviewed"]
                .as_bool()
                .unwrap_or(false),
            payload["request_id"].as_str().unwrap_or("unknown"),
            payload["replacement_request_id"]
                .as_str()
                .unwrap_or("unknown"),
            payload["side_effects_verified"].as_bool().unwrap_or(false)
        );
    }
    let summary = payload["text"].as_str().unwrap_or("");
    if summary.is_empty() {
        format!("[{sequence}] {kind}")
    } else {
        format!("[{sequence}] {kind}: {summary}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TranscriptEventKind {
    User,
    AssistantDelta,
    AssistantCompleted,
    Other,
}

pub(super) fn transcript_event_kind(event: &Value) -> TranscriptEventKind {
    transcript_event_kind_for(event_kind(event))
}

pub(super) fn event_kind(event: &Value) -> &str {
    event["type"].as_str().unwrap_or("event")
}

pub(super) fn transcript_event_kind_for(kind: &str) -> TranscriptEventKind {
    match kind {
        "user.input" => TranscriptEventKind::User,
        "assistant.delta" => TranscriptEventKind::AssistantDelta,
        "assistant.message.completed" => TranscriptEventKind::AssistantCompleted,
        _ => TranscriptEventKind::Other,
    }
}

pub(super) fn event_role_block_lines(
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    theme: &crate::theme::Theme,
) -> Vec<Line<'static>> {
    crate::view::role_block_lines(role, accent, text, width, None, true, theme)
}

pub(super) fn event_role_block_lines_incremental(
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    theme: &crate::theme::Theme,
    state: &mut crate::markdown::RenderState,
) -> Vec<Line<'static>> {
    crate::view::role_block_lines_incremental(role, accent, text, width, None, true, theme, state)
}

pub(super) fn append_display_event(lines: &mut Vec<Line<'static>>, sequence: u64, event: &Value) {
    lines.push(Line::raw(event_display_line(sequence, event)));
}

pub(super) fn interrupted_run_notice(snapshot: &SessionSnapshot) -> Option<&'static str> {
    (snapshot.run_status.as_deref() == Some("interrupted")).then_some(
        "此 session 有中断的 run；副作用结果未知。请检查历史/工具详情及工作区后，再决定是否以新请求重新运行。",
    )
}

#[cfg(test)]
mod reveal_tests {
    use super::*;

    #[test]
    fn reveal_render_hides_assistant_body_but_keeps_header() {
        let snapshot: SessionSnapshot = serde_json::from_value(serde_json::json!({
            "id":"ses_reveal",
            "title":"reveal",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":1,
            "run_status":"idle",
            "transcript":[{"kind":"assistant.message","text":"hello world"}]
        }))
        .unwrap();
        let (lines, blocks) = session_projection_transcript(&snapshot, 80);
        let mut reveal = crate::view::RevealState::new();
        reveal.reset_session("ses_reveal");
        reveal.advance("ses_reveal", &blocks, std::time::Instant::now(), false);
        reveal.synthetic_started(
            &blocks[0].key,
            std::time::Instant::now(),
            blocks[0].text.chars().count(),
            &blocks[0].text,
        );
        let rendered = reveal_render_lines(
            &lines,
            &blocks,
            &reveal,
            "ses_reveal",
            80,
            &crate::theme::Theme::current(),
            std::time::Instant::now(),
            false,
        );
        assert!(rendered[0].to_string().contains("Blora"));
        assert!(
            !rendered
                .iter()
                .any(|line| line.to_string().contains("hello"))
        );
    }
}
