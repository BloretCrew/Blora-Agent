// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Safety gates and state restoration for interrupted daemon runs.

use super::SessionSnapshot;
use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonEvent, EventStreamMessage};
use crate::event_pump::WakeSender;
use crate::theme::Theme;
use crate::view::AssistantBlock;
use crossterm::event::KeyCode;
use ratatui::text::Line;
use serde_json::Value;
use std::sync::mpsc::{self, Receiver};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Default)]
pub(super) struct LiveAssistant {
    key: String,
    text: String,
}

fn text_prefix_compatible(left: &str, right: &str) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

#[derive(Debug, Default)]
pub(super) struct RenderedBlock {
    text: String,
    grapheme_count: usize,
    key: String,
}

#[derive(Debug)]
pub(super) enum BaseSegment {
    Raw(Vec<Line<'static>>),
    User(String),
    Subagent(String),
    Assistant(String),
    RenderedAssistant(RenderedBlock),
}

impl BaseSegment {
    fn push_raw_lines(segments: &mut Vec<Self>, lines: impl IntoIterator<Item = Line<'static>>) {
        let mut lines = lines.into_iter().peekable();
        if lines.peek().is_none() {
            return;
        }
        match segments.last_mut() {
            Some(Self::Raw(existing)) => existing.extend(lines),
            _ => segments.push(Self::Raw(lines.collect())),
        }
    }

    fn push_raw_line(segments: &mut Vec<Self>, line: Line<'static>) {
        Self::push_raw_lines(segments, std::iter::once(line));
    }

    fn push_snapshot_raw(segments: &mut Vec<Self>, line: Line<'static>) {
        if !segments.is_empty() {
            let ends_with_blank = match segments.last() {
                Some(Self::Raw(lines)) => lines.last().is_some_and(|line| {
                    line.spans
                        .iter()
                        .all(|span| span.content.chars().all(char::is_whitespace))
                }),
                Some(
                    Self::User(_)
                    | Self::Subagent(_)
                    | Self::Assistant(_)
                    | Self::RenderedAssistant(_),
                ) => false,
                None => true,
            };
            if !ends_with_blank {
                Self::push_raw_line(segments, Line::default());
            }
        }
        Self::push_raw_line(segments, line);
    }
}

pub(super) struct EventFeed {
    pub(super) cursor: Option<(String, u64, std::time::Instant)>,
    pub(super) stream: Option<(String, Receiver<EventStreamMessage>)>,
    pub(super) lines: Vec<Line<'static>>,
    pub(super) transcript_blocks: Vec<crate::view::AssistantBlock>,
    pub(super) reveal: crate::view::RevealState,
    pub(super) session_id: String,
    pub(super) last_sequence: Option<u64>,
    pub(super) base_lines: Vec<Line<'static>>,
    pub(super) base_blocks: Vec<AssistantBlock>,
    pub(super) live_assistant: Option<LiveAssistant>,
    /// Completed event rows, split around assistant blocks. This keeps event
    /// history reflowable when the terminal width changes.
    pub(super) base_segments: Vec<BaseSegment>,
    pub(super) live_render_state: crate::markdown::RenderState,
    pub(super) layout_width: usize,
    pub(super) reduce_motion: bool,
    pub(super) wake: Option<WakeSender>,
    pub(super) needs_reflow: bool,
}

impl Default for EventFeed {
    fn default() -> Self {
        Self {
            cursor: None,
            stream: None,
            lines: Vec::new(),
            transcript_blocks: Vec::new(),
            reveal: crate::view::RevealState::new(),
            session_id: String::new(),
            last_sequence: None,
            base_lines: Vec::new(),
            base_blocks: Vec::new(),
            live_assistant: None,
            base_segments: Vec::new(),
            live_render_state: crate::markdown::RenderState::default(),
            layout_width: 80,
            reduce_motion: false,
            wake: None,
            needs_reflow: true,
        }
    }
}

pub(super) struct FeedUpdate {
    pub(super) redraw: bool,
    pub(super) message: Option<String>,
}

impl EventFeed {
    pub(super) fn set_wake(&mut self, wake: WakeSender) {
        self.wake = Some(wake);
    }

    pub(super) fn apply_update(update: FeedUpdate, message: &mut String, redraw: &mut bool) {
        if let Some(next_message) = update.message {
            *redraw |= update.redraw || *message != next_message;
            *message = next_message;
        } else {
            *redraw |= update.redraw;
        }
    }

    pub(super) fn review_history_action(
        &mut self,
        client: &DaemonClient,
        session_id: &str,
        recovery: &mut RecoveryState,
    ) -> String {
        if self.cursor.is_none() {
            return "session history cursor 尚未初始化，请重新附着。".to_owned();
        }
        let restart = recovery.is_required() && !recovery.history_reviewed();
        let result = self.review_history(client, session_id, recovery, restart);
        history_review_notice(result, recovery.is_required())
    }

    pub(super) fn history_load_failed(&self, recovery: &mut RecoveryState) {
        if recovery.is_required() {
            recovery.reset_review();
        }
    }

    pub(super) fn clear_stream(&mut self) {
        self.cursor = None;
        self.stream = None;
        self.reveal
            .reset_session_at("daemon", std::time::Instant::now());
        self.session_id.clear();
        self.last_sequence = None;
        self.lines.clear();
        self.transcript_blocks.clear();
        self.base_lines.clear();
        self.base_blocks.clear();
        self.live_assistant = None;
        self.base_segments.clear();
        self.live_render_state = crate::markdown::RenderState::default();
        self.needs_reflow = true;
    }

    fn rebuild_transcript(&mut self, now: std::time::Instant) {
        if self.needs_reflow {
            self.reflow_base();
        }
        let width = self.layout_width.max(16);
        let theme = Theme::current();
        self.lines.truncate(self.base_lines.len());
        self.transcript_blocks.truncate(self.base_blocks.len());
        if let Some(live) = self
            .live_assistant
            .as_ref()
            .filter(|live| !live.text.is_empty())
        {
            if !self.lines.is_empty() {
                self.lines.push(Line::default());
            }
            let start_line = self.lines.len();
            self.lines
                .extend(super::view::event_role_block_lines_incremental(
                    "Blora",
                    theme.sage,
                    &live.text,
                    width,
                    &theme,
                    &mut self.live_render_state,
                ));
            self.transcript_blocks.push(AssistantBlock {
                start_line,
                body_start_line: crate::view::assistant_body_start_line(start_line, true),
                end_line: self.lines.len(),
                text: live.text.clone(),
                grapheme_count: live.text.graphemes(true).count(),
                key: live.key.clone(),
                live: true,
                body_column: crate::view::assistant_body_column(width),
            });
        }
        self.reveal.advance(
            &self.session_id,
            &self.transcript_blocks,
            now,
            self.reduce_motion,
        );
    }

    fn begin_base_append(&mut self) {
        self.lines.truncate(self.base_lines.len());
        self.transcript_blocks.truncate(self.base_blocks.len());
    }

    fn extend_base_lines(&mut self, rendered: Vec<Line<'static>>) {
        self.begin_base_append();
        self.base_lines.extend(rendered.iter().cloned());
        self.lines.extend(rendered);
    }

    fn push_base_line(&mut self, line: Line<'static>) {
        self.begin_base_append();
        self.base_lines.push(line.clone());
        self.lines.push(line);
    }

    fn reflow_base(&mut self) {
        let width = self.layout_width.max(16);
        let theme = Theme::current();
        self.base_lines.clear();
        self.base_blocks.clear();
        for index in 0..self.base_segments.len() {
            match &self.base_segments[index] {
                BaseSegment::Raw(lines) => {
                    let lines = lines.clone();
                    self.base_lines.extend(lines);
                }
                BaseSegment::User(text) => {
                    let text = text.clone();
                    self.push_base_separator();
                    self.base_lines.extend(super::view::event_role_block_lines(
                        "you", theme.rose, &text, width, &theme,
                    ));
                }
                BaseSegment::Subagent(text) => {
                    let text = text.clone();
                    let label = crate::session_snapshot_view::subagent_label(&text);
                    self.push_base_separator();
                    self.base_lines
                        .extend(crate::view::role_block_lines_non_user(
                            &label, theme.sage, &text, width, None, true, &theme,
                        ));
                }
                BaseSegment::Assistant(text) => {
                    let text = text.clone();
                    self.push_base_separator();
                    let start_line = self.base_lines.len();
                    self.base_lines.extend(super::view::event_role_block_lines(
                        "Blora", theme.sage, &text, width, &theme,
                    ));
                    self.base_blocks.push(AssistantBlock {
                        start_line,
                        body_start_line: crate::view::assistant_body_start_line(start_line, true),
                        end_line: self.base_lines.len(),
                        grapheme_count: text.graphemes(true).count(),
                        text,
                        key: format!("assistant:snapshot:{}:{index}", self.session_id),
                        live: false,
                        body_column: crate::view::assistant_body_column(width),
                    });
                }
                BaseSegment::RenderedAssistant(block) => {
                    let block = RenderedBlock {
                        text: block.text.clone(),
                        grapheme_count: block.grapheme_count,
                        key: block.key.clone(),
                    };
                    self.push_base_separator();
                    let start_line = self.base_lines.len();
                    self.base_lines.extend(super::view::event_role_block_lines(
                        "Blora",
                        theme.sage,
                        &block.text,
                        width,
                        &theme,
                    ));
                    self.base_blocks.push(AssistantBlock {
                        start_line,
                        body_start_line: crate::view::assistant_body_start_line(start_line, true),
                        end_line: self.base_lines.len(),
                        text: block.text,
                        grapheme_count: block.grapheme_count,
                        key: block.key,
                        live: false,
                        body_column: crate::view::assistant_body_column(width),
                    });
                }
            }
        }
        self.lines.clone_from(&self.base_lines);
        self.transcript_blocks.clone_from(&self.base_blocks);
        self.needs_reflow = false;
    }

    fn push_base_separator(&mut self) {
        let ends_with_blank = self.base_lines.last().is_some_and(|line| {
            line.spans
                .iter()
                .all(|span| span.content.chars().all(char::is_whitespace))
        });
        if !self.base_lines.is_empty() && !ends_with_blank {
            self.base_lines.push(Line::default());
        }
    }

    fn has_base_segment_text(&self, text: &str) -> bool {
        self.base_segments.iter().any(|segment| match segment {
            BaseSegment::Assistant(existing)
            | BaseSegment::RenderedAssistant(RenderedBlock { text: existing, .. }) => {
                existing == text
            }
            BaseSegment::Raw(_) | BaseSegment::User(_) | BaseSegment::Subagent(_) => false,
        })
    }

    pub(super) fn set_layout(&mut self, width: usize, reduce_motion: bool) -> bool {
        let width = width.max(16);
        if self.layout_width == width && self.reduce_motion == reduce_motion {
            return false;
        }
        let now = std::time::Instant::now();
        self.layout_width = width;
        self.reduce_motion = reduce_motion;
        self.needs_reflow = true;
        if reduce_motion {
            self.reveal
                .advance(&self.session_id, &self.transcript_blocks, now, true);
        }
        if !self.base_segments.is_empty()
            || !self.base_lines.is_empty()
            || !self.base_blocks.is_empty()
            || self.live_assistant.is_some()
        {
            self.rebuild_transcript(now);
        }
        true
    }

    /// Merge a refreshed snapshot into the current transcript. Completed
    /// assistant blocks that have not arrived through SSE/history yet are
    /// appended without replacing existing blocks, so reveal progress and
    /// non-transcript event rows remain intact.
    pub(super) fn merge_snapshot_transcript(&mut self, snapshot: &SessionSnapshot) {
        let session_id = snapshot.id.as_str();
        let display = crate::session_snapshot_view::SessionDisplaySnapshot::from_daemon(snapshot);
        let same_session = self.session_id == session_id && self.has_snapshot_base();
        if !same_session {
            if self.session_id != session_id {
                self.reveal.begin(session_id);
            }
            self.session_id = snapshot.id.clone();
            self.live_assistant = None;
            self.base_segments = Self::snapshot_segments(&display);
        } else {
            self.merge_snapshot_live(display.live_assistant.as_deref(), session_id);
            for item in display.transcript {
                if let crate::session_snapshot_view::DisplayTranscriptItem::Assistant(text) = item {
                    if self.has_base_segment_text(&text) {
                        continue;
                    }
                    let live_key = self
                        .live_assistant
                        .as_ref()
                        .filter(|live| text_prefix_compatible(&text, &live.text))
                        .map(|live| live.key.clone());
                    if live_key.is_some() {
                        self.live_assistant = None;
                    }
                    self.base_segments
                        .push(BaseSegment::RenderedAssistant(RenderedBlock {
                            grapheme_count: text.graphemes(true).count(),
                            text,
                            key: live_key.unwrap_or_else(|| {
                                format!(
                                    "assistant:snapshot:{session_id}:{}",
                                    self.base_segments.len()
                                )
                            }),
                        }));
                }
            }
        }
        self.merge_snapshot_live(display.live_assistant.as_deref(), session_id);
        // Keep the reflow deferred until `rebuild_transcript` has refreshed
        // `base_lines`, so an incremental render never reads a stale base.
        self.needs_reflow = true;
        self.rebuild_transcript(std::time::Instant::now());
    }

    fn has_snapshot_base(&self) -> bool {
        !self.base_segments.is_empty() || self.live_assistant.is_some()
    }

    fn snapshot_segments(
        display: &crate::session_snapshot_view::SessionDisplaySnapshot,
    ) -> Vec<BaseSegment> {
        let theme = Theme::current();
        let mut segments = Vec::with_capacity(display.transcript.len());
        for item in &display.transcript {
            match item {
                crate::session_snapshot_view::DisplayTranscriptItem::User(text) => {
                    segments.push(BaseSegment::User(text.clone()));
                }
                crate::session_snapshot_view::DisplayTranscriptItem::Subagent(text) => {
                    segments.push(BaseSegment::Subagent(text.clone()));
                }
                crate::session_snapshot_view::DisplayTranscriptItem::Assistant(text) => {
                    segments.push(BaseSegment::Assistant(text.clone()));
                }
                other => {
                    let summary = crate::session_snapshot_view::format_display_item(other);
                    BaseSegment::push_snapshot_raw(
                        &mut segments,
                        Line::from(ratatui::text::Span::styled(summary, theme.dim())),
                    );
                }
            }
        }
        segments
    }

    fn merge_snapshot_live(&mut self, live: Option<&str>, session_id: &str) {
        let Some(live) = live.filter(|text| !text.is_empty()) else {
            return;
        };
        if !live.starts_with(
            self.live_assistant
                .as_ref()
                .map_or("", |live| live.text.as_str()),
        ) {
            self.live_render_state = crate::markdown::RenderState::default();
        }
        match self.live_assistant.as_mut() {
            Some(current) if live.starts_with(&current.text) => current.text = live.to_owned(),
            Some(current) if current.text.starts_with(live) => {}
            _ => {
                self.live_assistant = Some(LiveAssistant {
                    key: format!("live:{session_id}"),
                    text: live.to_owned(),
                });
            }
        }
    }

    pub(super) fn subscribe(&mut self, client: &DaemonClient, session_id: String, cursor: u64) {
        if self.session_id != session_id {
            self.reveal.begin(&session_id);
            self.live_assistant = None;
        }
        self.session_id = session_id.clone();
        self.last_sequence = Some(cursor);
        self.cursor = Some((session_id.clone(), cursor, std::time::Instant::now()));
        self.stream = Some((
            session_id.clone(),
            self.subscribe_stream(client, session_id, cursor),
        ));
    }

    fn subscribe_stream(
        &self,
        client: &DaemonClient,
        session_id: String,
        cursor: u64,
    ) -> Receiver<EventStreamMessage> {
        let wake = self.wake.clone();
        client.subscribe_events_with_wake(
            session_id,
            cursor,
            wake.map(|wake| Box::new(move || wake.notify()) as Box<dyn Fn() + Send + 'static>),
        )
    }

    pub(super) fn load_snapshot_transcript(
        &mut self,
        mut lines: Vec<Line<'static>>,
        mut blocks: Vec<crate::view::AssistantBlock>,
        session_id: &str,
        cursor: u64,
        live_assistant_text: Option<&str>,
    ) {
        let now = std::time::Instant::now();
        self.base_segments.clear();
        if let Some(index) = blocks.iter().position(|block| block.live) {
            let live = blocks.remove(index);
            if live.start_line < lines.len() {
                lines.truncate(live.start_line);
            }
            if lines.last().is_some_and(|line| {
                line.spans
                    .iter()
                    .all(|span| span.content.chars().all(char::is_whitespace))
            }) {
                lines.pop();
            }
            if live.text.is_empty() {
                self.live_assistant = None;
            } else {
                self.live_assistant = Some(LiveAssistant {
                    key: live.key,
                    text: live.text,
                });
            }
        } else if let Some(live) = live_assistant_text
            && !live.is_empty()
        {
            self.live_assistant = Some(LiveAssistant {
                key: format!("live:{session_id}"),
                text: live.to_owned(),
            });
        } else {
            self.live_assistant = None;
        }
        if self.session_id != session_id {
            self.reveal.begin(session_id);
        }
        self.base_segments = Self::segments_from_loaded(&lines, &blocks);
        self.base_lines = lines;
        self.base_blocks = blocks;
        self.session_id = session_id.to_owned();
        self.last_sequence = Some(cursor);
        self.needs_reflow = false;
        self.lines.clone_from(&self.base_lines);
        self.transcript_blocks.clone_from(&self.base_blocks);
        self.rebuild_transcript(now);
        let live_started = (self.live_assistant.is_some() && !self.reduce_motion).then_some(now);
        self.reveal.rebase_at(
            session_id,
            &self.transcript_blocks,
            live_started,
            self.reduce_motion,
        );
    }

    pub(super) fn load_snapshot(&mut self, snapshot: &SessionSnapshot, cursor: u64) {
        let now = std::time::Instant::now();
        let session_id = snapshot.id.as_str();
        let display = crate::session_snapshot_view::SessionDisplaySnapshot::from_daemon(snapshot);
        if self.session_id != session_id {
            self.reveal.begin(session_id);
            self.live_assistant = None;
            self.live_render_state = crate::markdown::RenderState::default();
        }
        self.session_id = snapshot.id.clone();
        self.base_segments = Self::snapshot_segments(&display);
        self.merge_snapshot_live(display.live_assistant.as_deref(), session_id);
        self.last_sequence = Some(cursor);
        self.needs_reflow = true;
        self.rebuild_transcript(now);
        let live_started = (self.live_assistant.is_some() && !self.reduce_motion).then_some(now);
        self.reveal.rebase_at(
            session_id,
            &self.transcript_blocks,
            live_started,
            self.reduce_motion,
        );
    }

    fn segments_from_loaded(
        lines: &[Line<'static>],
        blocks: &[AssistantBlock],
    ) -> Vec<BaseSegment> {
        let mut segments = Vec::new();
        let mut cursor = 0usize;
        for (index, block) in blocks.iter().enumerate() {
            let start = block.start_line.min(lines.len());
            if cursor < start {
                for line in &lines[cursor..start] {
                    BaseSegment::push_raw_line(&mut segments, line.clone());
                }
            }
            segments.push(BaseSegment::RenderedAssistant(RenderedBlock {
                text: block.text.clone(),
                grapheme_count: block.grapheme_count,
                key: block.key.clone(),
            }));
            cursor = block.end_line.min(lines.len()).max(start);
            if index + 1 < blocks.len() {
                let next_start = blocks[index + 1].start_line.min(lines.len());
                if cursor < next_start {
                    for line in &lines[cursor..next_start] {
                        BaseSegment::push_raw_line(&mut segments, line.clone());
                    }
                }
            }
        }
        let start = cursor.min(lines.len());
        for line in &lines[start..] {
            BaseSegment::push_raw_line(&mut segments, line.clone());
        }
        segments
    }

    pub(super) fn apply_live_event(
        &mut self,
        sequence: u64,
        event: &Value,
        now: std::time::Instant,
    ) {
        if self.apply_live_event_fields(sequence, super::view::event_kind(event), &event["payload"])
        {
            self.rebuild_transcript(now);
        }
    }

    fn apply_live_event_fields(&mut self, sequence: u64, kind: &str, payload: &Value) -> bool {
        match super::view::transcript_event_kind_for(kind) {
            super::view::TranscriptEventKind::User => {
                let theme = Theme::current();
                let text = payload["text"].as_str().unwrap_or("");
                let subagent = crate::session_snapshot_view::origin_from_text(text)
                    != crate::session_snapshot_view::Origin::User;
                if subagent {
                    let label = crate::session_snapshot_view::subagent_label(text);
                    self.base_segments
                        .push(BaseSegment::Subagent(text.to_owned()));
                    if !self.base_lines.is_empty() {
                        self.push_base_line(Line::default());
                    }
                    self.extend_base_lines(crate::view::role_block_lines_non_user(
                        &label,
                        theme.sage,
                        text,
                        self.layout_width.max(16),
                        None,
                        true,
                        &theme,
                    ));
                } else {
                    self.base_segments.push(BaseSegment::User(text.to_owned()));
                    if !self.base_lines.is_empty() {
                        self.push_base_line(Line::default());
                    }
                    self.extend_base_lines(super::view::event_role_block_lines(
                        "you",
                        theme.rose,
                        text,
                        self.layout_width.max(16),
                        &theme,
                    ));
                }
                // A user message begins a new turn; any prior uncompleted
                // assistant stream is no longer live.
                self.live_assistant = None;
            }
            super::view::TranscriptEventKind::AssistantDelta => {
                let delta = payload["text"].as_str().unwrap_or("");
                if delta.is_empty() {
                    return false;
                }
                let live = self.live_assistant.get_or_insert_with(|| LiveAssistant {
                    key: format!("live:daemon:{sequence}"),
                    text: String::new(),
                });
                live.text.push_str(delta);
            }
            super::view::TranscriptEventKind::AssistantCompleted => {
                let completed = payload["text"].as_str().unwrap_or("");
                let live = self.live_assistant.take();
                let key = live
                    .as_ref()
                    .map(|live| live.key.clone())
                    .unwrap_or_else(|| format!("assistant:daemon:{sequence}"));
                let text = if completed.is_empty() {
                    live.as_ref()
                        .map(|live| live.text.clone())
                        .unwrap_or_default()
                } else {
                    completed.to_owned()
                };
                if text.is_empty() {
                    return false;
                }
                let theme = Theme::current();
                let width = self.layout_width.max(16);
                self.base_segments
                    .push(BaseSegment::RenderedAssistant(RenderedBlock {
                        grapheme_count: text.graphemes(true).count(),
                        text: text.clone(),
                        key: key.clone(),
                    }));
                if !self.base_lines.is_empty() {
                    self.push_base_line(Line::default());
                }
                let start_line = self.base_lines.len();
                let rendered = super::view::event_role_block_lines_incremental(
                    "Blora",
                    theme.sage,
                    &text,
                    width,
                    &theme,
                    &mut self.live_render_state,
                );
                let end_line = start_line + rendered.len();
                self.extend_base_lines(rendered);
                let block = AssistantBlock {
                    start_line,
                    body_start_line: crate::view::assistant_body_start_line(start_line, true),
                    end_line,
                    grapheme_count: text.graphemes(true).count(),
                    text,
                    key,
                    live: false,
                    body_column: crate::view::assistant_body_column(width),
                };
                self.base_blocks.push(block.clone());
                self.transcript_blocks.push(block);
            }
            super::view::TranscriptEventKind::Other => {
                let line = super::view::event_display_line_fields(sequence, kind, payload);
                let line = Line::raw(line);
                if let Some(BaseSegment::Raw(lines)) = self.base_segments.last_mut() {
                    lines.push(line.clone());
                } else {
                    self.base_segments
                        .push(BaseSegment::Raw(vec![line.clone()]));
                }
                self.push_base_line(line);
            }
        }
        true
    }

    pub(super) fn apply_history_events(
        &mut self,
        after: u64,
        events: &[DaemonEvent],
        now: std::time::Instant,
    ) -> usize {
        let mut loaded = 0;
        let mut changed = false;
        for event in events.iter().filter(|event| event.sequence > after) {
            changed |=
                self.apply_live_event_fields(event.sequence, &event.event_type, &event.payload);
            self.last_sequence = Some(event.sequence);
            loaded += 1;
        }
        if changed {
            self.rebuild_transcript(now);
        }
        loaded
    }

    pub(super) fn apply_history_page(
        &mut self,
        cursor: &mut u64,
        events: &[DaemonEvent],
        now: std::time::Instant,
    ) -> (usize, bool) {
        let gap = events
            .iter()
            .find(|event| event.sequence > *cursor)
            .is_some_and(|event| event.sequence != cursor.saturating_add(1));
        let loaded = self.apply_history_events(*cursor, events, now);
        if let Some(last) = events.iter().rev().find(|event| event.sequence > *cursor) {
            *cursor = last.sequence;
        }
        (loaded, gap)
    }

    pub(super) fn apply_contiguous_history_page(
        &mut self,
        cursor: &mut u64,
        events: &[DaemonEvent],
        now: std::time::Instant,
    ) -> std::result::Result<usize, (usize, u64)> {
        let mut replayed = 0;
        let mut next_cursor = *cursor;
        let mut changed = false;
        for event in events.iter().filter(|event| event.sequence > *cursor) {
            if next_cursor.checked_add(1) != Some(event.sequence) {
                if changed {
                    self.rebuild_transcript(now);
                }
                *cursor = next_cursor;
                return Err((replayed, event.sequence));
            }
            changed |=
                self.apply_live_event_fields(event.sequence, &event.event_type, &event.payload);
            self.last_sequence = Some(event.sequence);
            next_cursor = event.sequence;
            replayed += 1;
        }
        if changed {
            self.rebuild_transcript(now);
        }
        *cursor = next_cursor;
        Ok(replayed)
    }

    pub(super) fn reveal_active(&self, now: std::time::Instant) -> bool {
        if self.transcript_blocks.is_empty() {
            return false;
        }
        self.reveal.reveal_active_for(&self.session_id, now)
    }

    pub(super) fn load_history(
        &mut self,
        client: &DaemonClient,
        session_id: &str,
        restart: bool,
    ) -> Result<HistoryUpdate, DaemonClientError> {
        let Some(cursor_session) = self.cursor.as_ref().map(|cursor| cursor.0.clone()) else {
            return Ok(HistoryUpdate {
                loaded: 0,
                gap: false,
                complete: false,
            });
        };
        if cursor_session != session_id {
            return Ok(HistoryUpdate {
                loaded: 0,
                gap: false,
                complete: false,
            });
        }

        let now = std::time::Instant::now();
        if restart {
            if let Some(cursor) = self.cursor.as_mut() {
                cursor.1 = 0;
            }
            self.base_lines.clear();
            self.base_blocks.clear();
            self.live_render_state = crate::markdown::RenderState::default();
            self.live_assistant = None;
            self.lines.clear();
            self.transcript_blocks.clear();
            self.reveal.reset_session_at(session_id, now);
            self.session_id = session_id.to_owned();
            self.last_sequence = None;
        }
        let mut update = HistoryUpdate {
            loaded: 0,
            gap: false,
            complete: false,
        };
        let mut cursor_value = self.cursor.as_ref().map_or(0, |cursor| cursor.1);
        let mut loaded = 0;
        let mut changed = false;
        let mut gap = false;
        loop {
            let page = client.event_page(session_id, cursor_value, 200)?;
            gap |= page
                .events
                .iter()
                .find(|event| event.sequence > cursor_value)
                .is_some_and(|event| event.sequence != cursor_value.saturating_add(1));
            for event in &page.events {
                if event.sequence <= cursor_value {
                    continue;
                }
                changed |=
                    self.apply_live_event_fields(event.sequence, &event.event_type, &event.payload);
                loaded += 1;
                self.last_sequence = Some(event.sequence);
                cursor_value = event.sequence;
            }
            if page.next_after > cursor_value {
                cursor_value = page.next_after;
            }
            if !page.has_more || page.next_after == page.after {
                update.complete = true;
                break;
            }
        }
        if changed {
            self.rebuild_transcript(now);
        }
        update.loaded = loaded;
        update.gap = gap;
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.1 = cursor_value;
        }
        // History loaded in one burst is a baseline, not a fresh animation.
        // Only a still-open live assistant keeps its reveal progress.
        let live_started = (self.live_assistant.is_some() && !self.reduce_motion).then_some(now);
        self.reveal.rebase_at(
            session_id,
            &self.transcript_blocks,
            live_started,
            self.reduce_motion,
        );
        Ok(update)
    }

    pub(super) fn finish_history_review(
        &mut self,
        client: &DaemonClient,
        session_id: &str,
        recovery: &mut RecoveryState,
        update: &HistoryUpdate,
    ) -> Option<u64> {
        if !update.complete {
            if recovery.is_required() {
                recovery.reset_review();
            }
            return None;
        }
        let history_cursor = self.cursor.as_ref()?.1;
        self.subscribe(client, session_id.to_owned(), history_cursor);
        if recovery.is_required() {
            recovery.mark_history_review(update.complete, update.gap);
        }
        Some(history_cursor)
    }

    pub(super) fn review_history(
        &mut self,
        client: &DaemonClient,
        session_id: &str,
        recovery: &mut RecoveryState,
        restart: bool,
    ) -> HistoryReviewResult {
        let update = match self.load_history(client, session_id, restart) {
            Ok(update) => update,
            Err(error) => {
                self.history_load_failed(recovery);
                return HistoryReviewResult::Failed(error);
            }
        };
        let Some(cursor) = self.finish_history_review(client, session_id, recovery, &update) else {
            return HistoryReviewResult::Incomplete;
        };
        HistoryReviewResult::Complete { update, cursor }
    }

    pub(super) fn sync(&mut self, client: &DaemonClient, message: &str) -> FeedUpdate {
        let Some((session_id, cursor, _)) = &self.cursor else {
            return FeedUpdate {
                redraw: false,
                message: None,
            };
        };
        let session_id = session_id.clone();
        let mut cursor_value = *cursor;
        if self
            .stream
            .as_ref()
            .is_none_or(|(stream_session, _)| stream_session != &session_id)
        {
            self.stream = Some((
                session_id.clone(),
                self.subscribe_stream(client, session_id.clone(), cursor_value),
            ));
        }
        let mut update = FeedUpdate {
            redraw: false,
            message: None,
        };
        let mut needs_replay = false;
        let mut live_events = Vec::new();
        if let Some((_, receiver)) = &self.stream {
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
                        if sequence > cursor_value.saturating_add(1) {
                            needs_replay = true;
                            break;
                        }
                        if sequence > cursor_value {
                            update.redraw = true;
                            cursor_value = sequence;
                            self.last_sequence = Some(sequence);
                            update.message =
                                Some(format!("daemon 新事件：{kind}，cursor={sequence}"));
                            live_events.push((sequence, item));
                        }
                    }
                    Ok(EventStreamMessage::Canonical(event)) => {
                        let kind = event.event_type.as_str();
                        if kind == "resync_required" {
                            needs_replay = true;
                            break;
                        }
                        if matches!(kind, "heartbeat" | "snapshot") {
                            continue;
                        }
                        let sequence = event.sequence;
                        if sequence > cursor_value.saturating_add(1) {
                            needs_replay = true;
                            break;
                        }
                        if sequence > cursor_value {
                            update.redraw = true;
                            cursor_value = sequence;
                            self.last_sequence = Some(sequence);
                            update.message =
                                Some(format!("daemon 新事件：{kind}，cursor={sequence}"));
                            live_events
                                .push((sequence, serde_json::to_value(&event).unwrap_or_default()));
                        }
                    }
                    Ok(EventStreamMessage::Disconnected(error)) => {
                        update.redraw = true;
                        update.message = Some(format!("SSE 断开，正在按 cursor 重连：{error}"));
                        self.stream = None;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.stream = None;
                        break;
                    }
                }
            }
        }
        let now = std::time::Instant::now();
        let mut changed = false;
        for (sequence, item) in live_events {
            changed |= self.apply_live_event_fields(
                sequence,
                super::view::event_kind(&item),
                &item["payload"],
            );
        }
        if changed {
            self.rebuild_transcript(now);
        }
        if needs_replay || self.stream.is_none() {
            self.stream = None;
            let mut replayed = 0usize;
            let mut replay_error = None;
            let mut replay_changed = false;
            'replay: loop {
                match client.event_page(&session_id, cursor_value, 200) {
                    Ok(page) => {
                        let page_after = cursor_value;
                        for event in &page.events {
                            if event.sequence <= cursor_value {
                                continue;
                            }
                            if cursor_value.checked_add(1) != Some(event.sequence) {
                                replay_error = Some(format!(
                                    "历史序号不连续：{cursor_value} → {}",
                                    event.sequence
                                ));
                                break 'replay;
                            }
                            replay_changed |= self.apply_live_event_fields(
                                event.sequence,
                                &event.event_type,
                                &event.payload,
                            );
                            self.last_sequence = Some(event.sequence);
                            cursor_value = event.sequence;
                            replayed += 1;
                        }
                        if page.next_after != cursor_value
                            || (page.has_more && cursor_value == page_after)
                        {
                            replay_error = Some("历史分页游标不一致".to_owned());
                            break 'replay;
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
            changed |= replay_changed;
            if changed {
                self.rebuild_transcript(now);
            }
            if replayed > 0 {
                let live_started =
                    (self.live_assistant.is_some() && !self.reduce_motion).then_some(now);
                self.reveal.rebase_at(
                    &session_id,
                    &self.transcript_blocks,
                    live_started,
                    self.reduce_motion,
                );
            }
            if let Some(error) = replay_error {
                let notice = format!("历史事件同步失败：{error}");
                update.redraw |= replayed > 0 || message != notice;
                update.message = Some(notice);
            } else {
                if replayed > 0 {
                    update.redraw = true;
                    update.message = Some(format!(
                        "已从 canonical history 补放 {replayed} 项，cursor={}",
                        cursor_value
                    ));
                }
                self.stream = Some((
                    session_id.clone(),
                    self.subscribe_stream(client, session_id.clone(), cursor_value),
                ));
            }
        }
        if let Some((_, cursor, _)) = &mut self.cursor {
            *cursor = cursor_value;
        }
        update
    }
}

pub(super) struct HistoryUpdate {
    pub(super) loaded: usize,
    pub(super) gap: bool,
    pub(super) complete: bool,
}

pub(super) enum HistoryReviewResult {
    Complete { update: HistoryUpdate, cursor: u64 },
    Incomplete,
    Failed(DaemonClientError),
}

pub(super) fn history_review_notice(
    result: HistoryReviewResult,
    recovery_required: bool,
) -> String {
    match result {
        HistoryReviewResult::Failed(DaemonClientError::Http { status: 409, .. }) => {
            "daemon 报告状态冲突，请刷新会话。".to_owned()
        }
        HistoryReviewResult::Failed(error) => format!("读取事件失败：{error}"),
        HistoryReviewResult::Incomplete => checklist_history_incomplete_notice().to_owned(),
        HistoryReviewResult::Complete { update, cursor } => format!(
            "已从 canonical history 补入 {} 项事件，cursor={}{}{}；SSE 已续接。",
            update.loaded,
            cursor,
            if update.gap {
                "；检测到序号缺口"
            } else {
                ""
            },
            if recovery_required && update.gap {
                "；历史不完整，不能确认恢复"
            } else {
                ""
            }
        ),
    }
}

#[derive(Default)]
pub(super) struct RecoveryState {
    pub(super) required: bool,
    pub(super) confirmed: bool,
    pub(super) history_reviewed: bool,
    pub(super) checklist_pending: bool,
    pub(super) interrupted_request_id: Option<String>,
    pub(super) confirmed_replacement_id: Option<String>,
    pub(super) pending_replacement_id: Option<String>,
}

pub(super) enum AcknowledgeResult {
    Confirmed,
    IncompleteReceipt,
    Failed(String),
    MissingRequestId,
}

pub(super) enum ChecklistStart {
    Started,
    ReviewRequired,
    MissingRequestId,
}

pub(super) enum ChecklistKeyAction {
    Confirm,
    Cancel,
    Explain,
}

pub(super) fn checklist_key_action(key: KeyCode) -> ChecklistKeyAction {
    match key {
        KeyCode::Char('y') => ChecklistKeyAction::Confirm,
        KeyCode::Char('n') | KeyCode::Esc => ChecklistKeyAction::Cancel,
        _ => ChecklistKeyAction::Explain,
    }
}

pub(super) fn checklist_start_notice(start: ChecklistStart) -> &'static str {
    match start {
        ChecklistStart::ReviewRequired => {
            "请先按 h 补放并检查 canonical history；若发现序号缺口，将保持禁止恢复。"
        }
        ChecklistStart::MissingRequestId => "缺少 interrupted request ID，无法记录恢复确认。",
        ChecklistStart::Started => {
            "请确认已逐项检查：1 canonical history；2 recorded tool evidence（仅事件，不代表副作用）；3 workspace changes；4 affected external systems。按 y 将这些项目作为你的声明写入审计事件，按 n/Esc 取消；你的声明不验证副作用是否安全。"
        }
    }
}

pub(super) fn checklist_ack_notice(result: &AcknowledgeResult) -> String {
    match result {
        AcknowledgeResult::Confirmed => {
            "已记录核对结果；下一次运行使用新的 request ID。".to_owned()
        }
        AcknowledgeResult::IncompleteReceipt => {
            "daemon 未返回完整核对回执；仍禁止提交新 run。".to_owned()
        }
        AcknowledgeResult::Failed(error) => {
            format!("恢复核对清单未持久化，仍禁止提交新 run：{error}")
        }
        AcknowledgeResult::MissingRequestId => {
            "缺少 interrupted request ID，无法记录恢复确认。".to_owned()
        }
    }
}

pub(super) fn checklist_history_incomplete_notice() -> &'static str {
    "history 分页未能完整前进，不能确认恢复核对清单。"
}

fn complete_acknowledgement_receipt(response: &serde_json::Value) -> bool {
    response["acknowledged"] == true
        && response["side_effects_verified"] == false
        && response["history_reviewed"] == true
        && response["tool_evidence_reviewed"] == true
        && response["workspace_reviewed"] == true
        && response["external_systems_reviewed"] == true
}

impl RecoveryState {
    pub(super) fn begin_checklist_notice(&mut self) -> String {
        checklist_start_notice(self.begin_checklist()).to_owned()
    }

    pub(super) fn handle_checklist_key(
        &mut self,
        key: KeyCode,
        client: &DaemonClient,
        lease: Option<(&str, &str)>,
    ) -> String {
        match checklist_key_action(key) {
            ChecklistKeyAction::Confirm => {
                let Some((session_id, client_id)) = lease else {
                    self.cancel_confirmation_without_lease();
                    return "session lease 已失效，未写入恢复核对清单。".to_owned();
                };
                checklist_ack_notice(&self.acknowledge(client, session_id, client_id))
            }
            ChecklistKeyAction::Cancel => {
                self.cancel_recovery_confirmation();
                "已取消恢复核对。".to_owned()
            }
            ChecklistKeyAction::Explain => "按 y 确认四类已检查项，或按 n/Esc 取消。".to_owned(),
        }
    }

    pub(super) fn begin_checklist(&mut self) -> ChecklistStart {
        if !self.can_acknowledge_review() {
            return ChecklistStart::ReviewRequired;
        }
        if self.interrupted_request_id.is_none() {
            return ChecklistStart::MissingRequestId;
        }
        self.checklist_pending = true;
        ChecklistStart::Started
    }

    pub(super) fn is_required(&self) -> bool {
        self.required
    }

    pub(super) fn checklist_is_pending(&self) -> bool {
        self.checklist_pending
    }

    pub(super) fn history_reviewed(&self) -> bool {
        self.history_reviewed
    }

    pub(super) fn acknowledge(
        &mut self,
        client: &DaemonClient,
        session_id: &str,
        client_id: &str,
    ) -> AcknowledgeResult {
        self.checklist_pending = false;
        let Some(interrupted_request_id) = self.interrupted_request_id.clone() else {
            return AcknowledgeResult::MissingRequestId;
        };
        let replacement_request_id = self.replacement_request_id().to_owned();
        match client.acknowledge_interrupted_run(
            session_id,
            &interrupted_request_id,
            client_id,
            &replacement_request_id,
            true,
            true,
            true,
            true,
        ) {
            Ok(response) if complete_acknowledgement_receipt(&response) => {
                self.confirm_recovery(replacement_request_id);
                AcknowledgeResult::Confirmed
            }
            Ok(_) => AcknowledgeResult::IncompleteReceipt,
            Err(error) => AcknowledgeResult::Failed(error.to_string()),
        }
    }

    pub(super) fn restore_interrupted(
        &mut self,
        request_id: &str,
        replacement_request_id: Option<&str>,
    ) {
        restore_interrupted_request(
            request_id,
            replacement_request_id,
            &mut self.required,
            &mut self.confirmed,
            &mut self.interrupted_request_id,
            &mut self.confirmed_replacement_id,
            &mut self.history_reviewed,
        );
    }

    pub(super) fn restore_snapshot(&mut self, snapshot: &SessionSnapshot) {
        restore_snapshot_recovery_state(
            snapshot,
            &mut self.required,
            &mut self.confirmed,
            &mut self.interrupted_request_id,
            &mut self.confirmed_replacement_id,
            &mut self.history_reviewed,
        );
    }

    pub(super) fn can_submit_run(&self) -> bool {
        can_submit_run(self.required, self.confirmed)
    }

    pub(super) fn request_id_for_submission(&self) -> String {
        self.confirmed_replacement_id
            .clone()
            .unwrap_or_else(|| blora_types::SessionId::generate().to_string())
    }

    pub(super) fn submission_succeeded(&mut self) {
        if self.confirmed {
            self.clear_after_submission();
        }
    }

    pub(super) fn can_acknowledge_review(&self) -> bool {
        can_acknowledge_recovery_review(self.required, self.history_reviewed, self.confirmed)
    }

    pub(super) fn replacement_request_id(&mut self) -> &str {
        recovery_replacement_request_id(&mut self.pending_replacement_id)
    }

    pub(super) fn confirm_recovery(&mut self, replacement_request_id: String) {
        self.confirmed = true;
        self.confirmed_replacement_id = Some(replacement_request_id);
        self.pending_replacement_id = None;
    }

    pub(super) fn cancel_recovery_confirmation(&mut self) {
        self.checklist_pending = false;
        self.pending_replacement_id = None;
    }

    pub(super) fn cancel_confirmation_without_lease(&mut self) {
        self.cancel_recovery_confirmation();
    }

    pub(super) fn clear_for_session_switch(&mut self) {
        self.required = false;
        self.confirmed = false;
        self.interrupted_request_id = None;
        self.confirmed_replacement_id = None;
        self.pending_replacement_id = None;
    }

    pub(super) fn clear_after_submission(&mut self) {
        self.required = false;
        self.confirmed = false;
        self.interrupted_request_id = None;
        self.confirmed_replacement_id = None;
        self.pending_replacement_id = None;
    }

    pub(super) fn reset_review(&mut self) {
        self.history_reviewed = false;
    }

    pub(super) fn mark_history_review(&mut self, complete: bool, gap: bool) {
        self.history_reviewed = recovery_history_is_reviewable(complete, gap);
    }
}

pub(super) fn restore_interrupted_request(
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

pub(super) fn can_submit_run(recovery_required: bool, recovery_confirmed: bool) -> bool {
    !recovery_required || recovery_confirmed
}

pub(super) fn recovery_replacement_request_id(pending: &mut Option<String>) -> &str {
    pending.get_or_insert_with(|| blora_types::SessionId::generate().to_string())
}

pub(super) fn recovery_history_is_reviewable(complete: bool, gap: bool) -> bool {
    complete && !gap
}

pub(super) fn can_acknowledge_recovery_review(
    recovery_required: bool,
    history_reviewed: bool,
    recovery_confirmed: bool,
) -> bool {
    recovery_required && history_reviewed && !recovery_confirmed
}

pub(super) fn restore_snapshot_recovery_state(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_update_commits_notice_and_redraw_together() {
        let mut message = "old".to_owned();
        let mut redraw = false;
        EventFeed::apply_update(
            FeedUpdate {
                redraw: false,
                message: Some("new".to_owned()),
            },
            &mut message,
            &mut redraw,
        );
        assert_eq!(message, "new");
        assert!(redraw);

        redraw = false;
        EventFeed::apply_update(
            FeedUpdate {
                redraw: true,
                message: None,
            },
            &mut message,
            &mut redraw,
        );
        assert_eq!(message, "new");
        assert!(redraw);
    }

    #[test]
    fn history_review_notice_preserves_conflict_gap_and_success_messages() {
        assert_eq!(
            history_review_notice(
                HistoryReviewResult::Failed(DaemonClientError::Http {
                    status: 409,
                    message: "conflict".to_owned(),
                }),
                false,
            ),
            "daemon 报告状态冲突，请刷新会话。"
        );
        assert_eq!(
            history_review_notice(HistoryReviewResult::Incomplete, true),
            checklist_history_incomplete_notice()
        );
        let notice = history_review_notice(
            HistoryReviewResult::Complete {
                update: HistoryUpdate {
                    loaded: 3,
                    gap: true,
                    complete: true,
                },
                cursor: 8,
            },
            true,
        );
        assert!(notice.contains("补入 3 项事件，cursor=8"));
        assert!(notice.contains("检测到序号缺口"));
        assert!(notice.contains("不能确认恢复"));
    }

    #[test]
    fn history_load_failure_invalidates_recovery_review_only_when_required() {
        let mut recovery = RecoveryState::default();
        recovery.history_reviewed = true;
        EventFeed {
            cursor: None,
            stream: None,
            lines: Vec::new(),
            ..Default::default()
        }
        .history_load_failed(&mut recovery);
        assert!(recovery.history_reviewed);

        recovery.required = true;
        EventFeed {
            cursor: None,
            stream: None,
            lines: Vec::new(),
            ..Default::default()
        }
        .history_load_failed(&mut recovery);
        assert!(!recovery.history_reviewed);
    }

    #[test]
    fn checklist_keys_preserve_explicit_confirmation_gate() {
        assert!(matches!(
            checklist_key_action(KeyCode::Char('y')),
            ChecklistKeyAction::Confirm
        ));
        assert!(matches!(
            checklist_key_action(KeyCode::Char('n')),
            ChecklistKeyAction::Cancel
        ));
        assert!(matches!(
            checklist_key_action(KeyCode::Esc),
            ChecklistKeyAction::Cancel
        ));
        assert!(matches!(
            checklist_key_action(KeyCode::Enter),
            ChecklistKeyAction::Explain
        ));
    }

    #[test]
    fn checklist_notice_mapping_preserves_safety_and_failure_feedback() {
        assert!(
            checklist_start_notice(ChecklistStart::ReviewRequired).contains("canonical history")
        );
        assert!(
            checklist_start_notice(ChecklistStart::MissingRequestId)
                .contains("interrupted request ID")
        );
        assert!(checklist_start_notice(ChecklistStart::Started).contains("声明不验证副作用"));
        assert!(
            checklist_ack_notice(&AcknowledgeResult::Confirmed)
                .contains("下一次运行使用新的 request ID")
        );
        assert!(
            checklist_ack_notice(&AcknowledgeResult::IncompleteReceipt)
                .contains("仍禁止提交新 run")
        );
        assert!(
            checklist_ack_notice(&AcknowledgeResult::Failed("offline".to_owned()))
                .contains("offline")
        );
        assert!(
            checklist_ack_notice(&AcknowledgeResult::MissingRequestId)
                .contains("interrupted request ID")
        );
        assert!(checklist_history_incomplete_notice().contains("不能确认恢复核对清单"));
    }

    fn snapshot(
        run_status: &str,
        interrupted: Option<&str>,
        replacement: Option<&str>,
    ) -> SessionSnapshot {
        serde_json::from_value(serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":0,
            "run_status":run_status,
            "interrupted_request_id":interrupted,
            "recovery_replacement_request_id":replacement
        }))
        .unwrap()
    }

    fn snapshot_with_transcript(
        id: &str,
        transcript: serde_json::Value,
        live: Option<&str>,
    ) -> SessionSnapshot {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": "test",
            "workspace_path": "/workspace",
            "mode": "code",
            "status": "active",
            "last_sequence": 4,
            "run_status": "idle",
            "transcript": transcript,
            "live_assistant_text": live
        }))
        .unwrap()
    }

    #[test]
    fn recovery_state_restores_confirmation_only_with_replacement_id() {
        let mut confirmed = RecoveryState::default();
        confirmed.restore_snapshot(&snapshot(
            "interrupted",
            Some("req_interrupted"),
            Some("req_replacement"),
        ));
        assert!(confirmed.required);
        assert!(confirmed.confirmed);
        assert!(confirmed.history_reviewed);
        assert_eq!(
            confirmed.interrupted_request_id.as_deref(),
            Some("req_interrupted")
        );
        assert_eq!(
            confirmed.confirmed_replacement_id.as_deref(),
            Some("req_replacement")
        );
        assert!(confirmed.can_submit_run());

        let mut unconfirmed = RecoveryState::default();
        unconfirmed.restore_snapshot(&snapshot("interrupted", Some("req_unreviewed"), None));
        assert!(unconfirmed.required);
        assert!(!unconfirmed.confirmed);
        assert!(!unconfirmed.history_reviewed);
        assert!(!unconfirmed.can_submit_run());
    }

    #[test]
    fn recovery_state_requires_complete_gap_free_history_and_explicit_ack() {
        let mut state = RecoveryState::default();
        state.restore_interrupted("req_interrupted", None);
        assert!(!state.can_acknowledge_review());
        state.mark_history_review(true, true);
        assert!(!state.can_acknowledge_review());
        state.mark_history_review(true, false);
        assert!(state.can_acknowledge_review());
        let first = state.replacement_request_id().to_owned();
        assert_eq!(state.replacement_request_id(), first);
        state.confirm_recovery(first.clone());
        assert!(state.confirmed);
        assert!(!state.can_acknowledge_review());
        assert!(state.can_submit_run());
    }

    #[test]
    fn missing_lease_cancellation_clears_pending_replacement_without_confirming() {
        let mut state = RecoveryState::default();
        state.restore_interrupted("req_interrupted", None);
        state.mark_history_review(true, false);
        assert!(matches!(state.begin_checklist(), ChecklistStart::Started));
        let _ = state.replacement_request_id();
        state.cancel_confirmation_without_lease();
        assert!(!state.checklist_is_pending());
        assert!(state.pending_replacement_id.is_none());
        assert!(!state.confirmed);
        assert!(!state.can_submit_run());
    }

    #[test]
    fn session_switch_and_run_submission_clear_recovery_state() {
        let mut switched = RecoveryState::default();
        switched.restore_interrupted("req_old", Some("req_new"));
        switched.checklist_pending = true;
        switched.clear_for_session_switch();
        assert!(!switched.required);
        assert!(!switched.confirmed);
        assert!(switched.checklist_pending);
        assert_eq!(switched.interrupted_request_id, None);

        switched.restore_interrupted("req_next", Some("req_replacement"));
        switched.clear_after_submission();
        assert!(!switched.required);
        assert!(!switched.confirmed);
        assert_eq!(switched.interrupted_request_id, None);
    }

    #[test]
    fn submission_uses_confirmed_replacement_and_clears_only_after_success() {
        let mut recovery = RecoveryState::default();
        recovery.restore_interrupted("req_interrupted", None);
        recovery.mark_history_review(true, false);
        let replacement = recovery.replacement_request_id().to_owned();
        recovery.confirm_recovery(replacement.clone());

        assert_eq!(recovery.request_id_for_submission(), replacement);
        assert_eq!(recovery.request_id_for_submission(), replacement);
        recovery.submission_succeeded();
        assert!(!recovery.required);
        assert!(!recovery.confirmed);
        assert!(recovery.confirmed_replacement_id.is_none());

        let mut unconfirmed = RecoveryState::default();
        unconfirmed.restore_interrupted("req_interrupted", None);
        let request_id = unconfirmed.request_id_for_submission();
        assert_ne!(request_id, "req_interrupted");
        unconfirmed.submission_succeeded();
        assert!(unconfirmed.required);
        assert!(!unconfirmed.can_submit_run());
    }

    #[test]
    fn history_pages_skip_replayed_events_and_report_sequence_gaps() {
        let event = |sequence| DaemonEvent {
            sequence,
            event_type: "assistant.message.completed".to_owned(),
            payload: serde_json::json!({"text": format!("event {sequence}")}),
        };
        let mut cursor = 2;
        let mut feed = EventFeed::default();
        let now = std::time::Instant::now();
        let (loaded, gap) = feed.apply_history_page(&mut cursor, &[event(2), event(3)], now);
        assert_eq!((loaded, gap, cursor), (1, false, 3));
        assert_eq!(feed.base_blocks.len(), 1);
        assert!(
            feed.lines
                .iter()
                .any(|line| line.to_string().contains("event 3"))
        );
        assert!(
            !feed
                .lines
                .iter()
                .any(|line| line.to_string().contains("event 2"))
        );

        let (loaded, gap) = feed.apply_history_page(&mut cursor, &[event(5)], now);
        assert_eq!((loaded, gap, cursor), (1, true, 5));
        assert_eq!(feed.base_blocks.len(), 2);
        assert!(
            feed.lines
                .iter()
                .any(|line| line.to_string().contains("event 5"))
        );
    }

    #[test]
    fn contiguous_replay_stops_at_first_gap_without_advancing_past_it() {
        let event = |sequence| DaemonEvent {
            sequence,
            event_type: "assistant.message.completed".to_owned(),
            payload: serde_json::json!({"text": format!("event {sequence}")}),
        };
        let mut cursor = 4;
        let mut feed = EventFeed::default();
        let now = std::time::Instant::now();
        assert_eq!(
            feed.apply_contiguous_history_page(&mut cursor, &[event(5), event(6)], now),
            Ok(2)
        );
        assert_eq!(cursor, 6);
        assert_eq!(feed.base_blocks.len(), 2);

        assert_eq!(
            feed.apply_contiguous_history_page(&mut cursor, &[event(7), event(9), event(10)], now),
            Err((1, 9))
        );
        assert_eq!(cursor, 7);
        assert_eq!(feed.base_blocks.len(), 3);
        assert!(
            !feed
                .lines
                .iter()
                .any(|line| line.to_string().contains("event 9"))
        );
    }

    #[test]
    fn history_replay_baseline_keeps_replayed_messages_visible_and_live_reveals() {
        let start = std::time::Instant::now();
        let mut feed = EventFeed {
            session_id: "ses_history".to_owned(),
            cursor: Some(("ses_history".to_owned(), 0, start)),
            ..Default::default()
        };
        let mut cursor = 0;
        let events = [
            DaemonEvent {
                sequence: 1,
                event_type: "user.input".to_owned(),
                payload: serde_json::json!({"text": "question"}),
            },
            DaemonEvent {
                sequence: 2,
                event_type: "assistant.message.completed".to_owned(),
                payload: serde_json::json!({"text": "historical answer"}),
            },
            DaemonEvent {
                sequence: 3,
                event_type: "assistant.delta".to_owned(),
                payload: serde_json::json!({"text": "live answer"}),
            },
        ];
        assert_eq!(feed.apply_history_page(&mut cursor, &events, start).0, 3);
        feed.reveal.rebase_at(
            "ses_history",
            &feed.transcript_blocks,
            (feed.live_assistant.is_some()).then_some(start),
            false,
        );
        let counts = feed
            .reveal
            .counts("ses_history", &feed.transcript_blocks, start, false);
        assert_eq!(counts, vec![None, Some(0)]);
    }

    #[test]
    fn daemon_delta_progress_continues_into_completed_reply() {
        let start = std::time::Instant::now();
        let mut feed = EventFeed {
            session_id: "ses_live".to_owned(),
            layout_width: 80,
            ..Default::default()
        };
        feed.apply_live_event(
            1,
            &serde_json::json!({"type":"assistant.delta","payload":{"text":"hello"}}),
            start,
        );
        let mid = start + std::time::Duration::from_millis(48);
        feed.apply_live_event(
            2,
            &serde_json::json!({"type":"assistant.delta","payload":{"text":" world"}}),
            mid,
        );
        let counts = feed
            .reveal
            .counts("ses_live", &feed.transcript_blocks, mid, false);
        assert_eq!(counts, vec![Some(2)]);

        feed.apply_live_event(
            3,
            &serde_json::json!({"type":"assistant.message.completed","payload":{"text":"hello world!"}}),
            mid + std::time::Duration::from_millis(1),
        );
        let counts = feed
            .reveal
            .counts("ses_live", &feed.transcript_blocks, mid, false);
        assert_eq!(counts, vec![Some(2)]);
        assert_eq!(feed.base_blocks.len(), 1);
    }

    #[test]
    fn snapshot_restore_keeps_history_visible_and_live_reply_animating() {
        let mut feed = EventFeed {
            layout_width: 80,
            ..Default::default()
        };
        let snapshot = snapshot_with_transcript(
            "ses_snapshot",
            serde_json::json!([
                {"kind":"user.message","text":"question"},
                {"kind":"assistant.message","text":"historical answer"}
            ]),
            Some("snapshot live text"),
        );
        let (lines, blocks) = super::super::view::session_projection_transcript(&snapshot, 80);
        feed.load_snapshot_transcript(lines, blocks, "ses_snapshot", 4, None);
        let now = std::time::Instant::now();
        let counts = feed
            .reveal
            .counts("ses_snapshot", &feed.transcript_blocks, now, false);
        assert_eq!(counts[0], None);
        assert!(matches!(counts[1], Some(0..=1)));
        assert!(feed.reveal_active(now));
    }

    #[test]
    fn snapshot_restore_obeys_reduce_motion_without_reveal_tick() {
        let mut feed = EventFeed {
            layout_width: 80,
            reduce_motion: true,
            ..Default::default()
        };
        let snapshot = snapshot_with_transcript(
            "ses_reduce",
            serde_json::json!([
                {"kind":"assistant.message","text":"historical answer"}
            ]),
            Some("snapshot live text"),
        );
        let (lines, blocks) = super::super::view::session_projection_transcript(&snapshot, 80);
        feed.load_snapshot_transcript(lines, blocks, "ses_reduce", 4, None);

        assert!(!feed.reveal_active(std::time::Instant::now()));
        assert!(
            feed.lines
                .iter()
                .any(|line| line.to_string().contains("historical answer"))
        );
        assert!(
            feed.lines
                .iter()
                .any(|line| line.to_string().contains("snapshot live text"))
        );
    }

    #[test]
    fn snapshot_merge_appends_completed_reply_once_and_preserves_live_progress() {
        let start = std::time::Instant::now();
        let mut feed = EventFeed {
            session_id: "ses_merge".to_owned(),
            layout_width: 80,
            ..Default::default()
        };
        feed.apply_live_event(
            1,
            &serde_json::json!({"type":"assistant.delta","payload":{"text":"first "}}),
            start,
        );
        feed.apply_live_event(
            2,
            &serde_json::json!({"type":"assistant.delta","payload":{"text":"reply"}}),
            start + std::time::Duration::from_millis(24),
        );
        let snapshot = snapshot_with_transcript(
            "ses_merge",
            serde_json::json!([{"kind":"assistant.message","text":"first reply"}]),
            None,
        );

        feed.merge_snapshot_transcript(&snapshot);
        assert!(feed.live_assistant.is_none());
        assert_eq!(feed.base_blocks.len(), 1);
        assert_eq!(
            feed.lines
                .iter()
                .filter(|line| line.to_string().contains("first reply"))
                .count(),
            1
        );
        let counts = feed
            .reveal
            .counts("ses_merge", &feed.transcript_blocks, start, false);
        assert!(matches!(counts[0], Some(0..=1)));

        feed.merge_snapshot_transcript(&snapshot);
        assert_eq!(feed.base_blocks.len(), 1);
    }

    #[test]
    fn snapshot_merge_does_not_rewind_longer_live_text_and_clears_on_session_switch() {
        let mut feed = EventFeed {
            session_id: "ses_merge".to_owned(),
            layout_width: 80,
            ..Default::default()
        };
        feed.apply_live_event(
            1,
            &serde_json::json!({"type":"assistant.delta","payload":{"text":"hello world"}}),
            std::time::Instant::now(),
        );
        let stale = snapshot_with_transcript("ses_merge", serde_json::json!([]), Some("hello"));
        feed.merge_snapshot_transcript(&stale);
        assert_eq!(
            feed.live_assistant.as_ref().map(|live| live.text.as_str()),
            Some("hello world")
        );

        let switched = snapshot_with_transcript("ses_other", serde_json::json!([]), None);
        feed.merge_snapshot_transcript(&switched);
        assert_eq!(feed.session_id, "ses_other");
        assert!(feed.live_assistant.is_none());
    }

    #[test]
    fn snapshot_transcript_restores_live_assistant_text_without_a_live_block() {
        let mut feed = EventFeed::default();
        feed.load_snapshot_transcript(
            Vec::new(),
            Vec::new(),
            "ses_snapshot",
            4,
            Some("snapshot live text"),
        );

        let live = feed
            .live_assistant
            .as_ref()
            .expect("live assistant restored");
        assert_eq!(live.key, "live:ses_snapshot");
        assert_eq!(live.text, "snapshot live text");
        assert!(
            feed.lines
                .iter()
                .any(|line| line.to_string().contains("snapshot live text"))
        );
    }

    #[test]
    fn sync_does_not_duplicate_current_cursor_events_replayed_after_sse_disconnect() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let read_request = |stream: &mut std::net::TcpStream| {
                let mut bytes = Vec::new();
                while !bytes.ends_with(b"\r\n\r\n") {
                    let mut byte = [0_u8; 1];
                    stream.read_exact(&mut byte).unwrap();
                    bytes.push(byte[0]);
                }
                String::from_utf8_lossy(&bytes).into_owned()
            };

            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            assert!(request.starts_with("GET /health HTTP/1.1"), "{request}");
            let health = r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{health}",
                health.len()
            )
            .unwrap();

            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            assert!(
                request.starts_with(
                    "GET /api/sessions/ses_sync/events?after=2&canonical=true HTTP/1.1"
                ),
                "{request}"
            );
            let event = "data: {\"sequence\":3,\"type\":\"assistant.message.completed\",\"payload\":{\"text\":\"event 3\"}}\n\n";
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{event}"
            )
            .unwrap();
            drop(stream);

            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            assert!(
                request.starts_with(
                    "GET /api/sessions/ses_sync/events/history?after=3&limit=200 HTTP/1.1"
                ),
                "{request}"
            );
            let page = r#"{"events":[{"sequence":3,"type":"assistant.message.completed","payload":{"text":"event 3"}},{"sequence":4,"type":"assistant.message.completed","payload":{"text":"event 4"}}],"after":3,"next_after":4,"has_more":false}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            )
            .unwrap();
        });

        let client = DaemonClient::connect_with_token(endpoint, None).unwrap();
        let mut feed = EventFeed {
            session_id: "ses_sync".to_owned(),
            cursor: Some(("ses_sync".to_owned(), 2, std::time::Instant::now())),
            ..Default::default()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while feed.last_sequence != Some(4) && std::time::Instant::now() < deadline {
            feed.sync(&client, "");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        assert_eq!(feed.last_sequence, Some(4));
        assert_eq!(feed.base_blocks.len(), 2);
        assert_eq!(
            feed.lines
                .iter()
                .filter(|line| line.to_string().contains("event 3"))
                .count(),
            1
        );
        assert_eq!(
            feed.lines
                .iter()
                .filter(|line| line.to_string().contains("event 4"))
                .count(),
            1
        );
        server.join().unwrap();
    }

    #[test]
    fn replacement_request_id_is_stable_until_cleared() {
        let mut pending = None;
        let first = recovery_replacement_request_id(&mut pending).to_owned();
        assert_eq!(recovery_replacement_request_id(&mut pending), first);
        pending = None;
        assert_ne!(recovery_replacement_request_id(&mut pending), first);
    }

    #[test]
    fn run_submission_requires_confirmation_after_interruption() {
        assert!(can_submit_run(false, false));
        assert!(!can_submit_run(true, false));
        assert!(can_submit_run(true, true));
    }

    #[test]
    fn history_must_be_complete_and_gap_free_before_review() {
        assert!(recovery_history_is_reviewable(true, false));
        assert!(!recovery_history_is_reviewable(true, true));
        assert!(!recovery_history_is_reviewable(false, false));
    }

    #[test]
    fn review_ack_requires_required_review_and_no_prior_ack() {
        assert!(!can_acknowledge_recovery_review(true, false, false));
        assert!(can_acknowledge_recovery_review(true, true, false));
        assert!(!can_acknowledge_recovery_review(true, true, true));
    }

    #[test]
    fn checklist_can_begin_only_after_review_and_with_interrupted_request() {
        let mut state = RecoveryState::default();
        state.required = true;
        assert!(matches!(
            state.begin_checklist(),
            ChecklistStart::ReviewRequired
        ));
        assert!(!state.checklist_is_pending());

        state.history_reviewed = true;
        assert!(matches!(
            state.begin_checklist(),
            ChecklistStart::MissingRequestId
        ));
        assert!(!state.checklist_is_pending());

        state.interrupted_request_id = Some("req_interrupted".to_owned());
        assert!(matches!(state.begin_checklist(), ChecklistStart::Started));
        assert!(state.checklist_is_pending());
    }

    #[test]
    fn recovery_ack_requires_complete_receipt_and_never_claims_side_effect_safety() {
        let complete = serde_json::json!({
            "acknowledged": true,
            "side_effects_verified": false,
            "history_reviewed": true,
            "tool_evidence_reviewed": true,
            "workspace_reviewed": true,
            "external_systems_reviewed": true
        });
        assert!(complete_acknowledgement_receipt(&complete));

        for incomplete in [
            serde_json::json!({}),
            serde_json::json!({"acknowledged": true}),
            serde_json::json!({
                "acknowledged": true,
                "side_effects_verified": true,
                "history_reviewed": true,
                "tool_evidence_reviewed": true,
                "workspace_reviewed": true,
                "external_systems_reviewed": true
            }),
            serde_json::json!({
                "acknowledged": true,
                "side_effects_verified": false,
                "history_reviewed": true,
                "tool_evidence_reviewed": true,
                "workspace_reviewed": true,
                "external_systems_reviewed": false
            }),
        ] {
            assert!(!complete_acknowledgement_receipt(&incomplete));
        }
    }
}
